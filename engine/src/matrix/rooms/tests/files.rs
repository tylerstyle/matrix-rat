//! Files on their way into a room: how far one is, which of several counts as sent when the send is
//! stopped or one is refused, and what the next start says of a big one that was cut off.

use std::time::Duration;

use super::{app_in, fake_client_with_cache, in_memory, live_timelines_of, saying, timeline_where};

/// Files whose send the session stops before the first is in the send queue (here
/// it waits for the server's upload limit, which never comes) are answered as not
/// sent, so that they and their caption go back to the composer. Before, the answer
/// never came: the files were neither sent nor given back.
#[tokio::test(flavor = "multi_thread")]
async fn files_stopped_before_the_send_queue_has_them_are_answered_as_not_sent() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!stopped:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            request
                .path
                .ends_with("/media/config")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let scratch = crate::upload::tests::Scratch::new("stopped-files");
    let path = scratch.file("notes.txt", b"notes");
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 4,
            room_id: ROOM.to_owned(),
            files: vec![path.into()],
            caption: Some(crate::format::parse("the caption")),
            reply_to: None,
            noted: Vec::new(),
        })
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The session ends (stopped, as after a logout: the timelines stay until the
    // worker lets go of them).
    timelines.stop().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::FilesNotSent { send, reason }) => return (send, reason),
                Some(MatrixEvent::FilesSent(_)) => panic!("the files were not sent"),
                Some(_) => {}
                None => panic!("no answer"),
            }
        }
    })
    .await
    .expect("files stopped half-way are answered");
    drop(timelines);
    assert_eq!(answer.0, 4);
    assert_eq!(answer.1, "The connection stopped before it was sent");
}

/// Files whose send the session stops after the first, with the caption, is in the
/// send queue: the files not reached yet are answered as not sent, from the second
/// on, so that they wait in the composer again. Before, the answer said that all of
/// them were sent.
#[tokio::test(flavor = "multi_thread")]
async fn files_stopped_after_the_first_is_queued_are_answered_as_partly_sent() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!partly:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    // The second file is made ready only once the test lets it: the session ends
    // while it waits.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let made = Arc::new(AtomicUsize::new(0));
    timelines.uploads.prepare_with(Arc::new({
        let made = Arc::clone(&made);
        move |file, metadata, limit, progress| {
            if made.fetch_add(1, Ordering::SeqCst) == 1 {
                let _ = held.lock().unwrap().recv();
            }
            crate::matrix::upload::prepare(file, metadata, limit, progress)
        }
    }));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let files = ["one.txt", "two.txt", "three.txt"].map(in_memory).into();
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 5,
            room_id: ROOM.to_owned(),
            files,
            caption: Some(crate::format::parse("the caption")),
            reply_to: None,
            noted: Vec::new(),
        })
        .await;
    // The first is in the send queue once the second is being made ready.
    tokio::time::timeout(Duration::from_secs(10), async {
        while made.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the second file is made ready");
    // The session ends (stopped, as after a logout).
    timelines.stop().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::FilesPartlySent { send, from, reason }) => {
                    return (send, from, reason);
                }
                Some(MatrixEvent::FilesSent(_)) => panic!("not all of them were sent"),
                Some(MatrixEvent::FilesNotSent { .. }) => panic!("the first was sent"),
                Some(_) => {}
                None => panic!("no answer"),
            }
        }
    })
    .await
    .expect("files stopped part-way are answered");
    drop(timelines);
    let _ = release.send(());
    assert_eq!(
        answer,
        (5, 1, "The connection stopped before it was sent".to_owned())
    );
}

/// A send is stopped, as a crash stops it, just as the note of a file that had waited its
/// turn is being taken from the store. The app was not told of that file yet, so the
/// answer that is owed says how it went: one that went is not among those not sent, and
/// one that was refused still is. Its note is still there, for the app to know it by.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_stopped_as_the_note_of_a_file_goes_counts_that_file_once() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::matrix::big_upload::{WaitingFile, take_interrupted};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!noted:localhost";
    let names = ["one.txt", "two.txt", "three.txt"];
    let stopped = "The connection stopped before it was sent";
    let partly = |from: usize| MatrixEvent::FilesPartlySent {
        send: 7,
        from,
        reason: stopped.to_owned(),
    };
    let gone = MatrixEvent::FilesNotSent {
        send: 7,
        reason: "one.txt does not exist".to_owned(),
    };
    // The file whose note goes, whether it was refused, and the answer owed then.
    for (at, refused, owed) in [
        (1, false, partly(2)),
        (2, false, MatrixEvent::FilesSent(7)),
        (1, true, partly(1)),
        (0, true, gone),
    ] {
        let server = fake::Server::start(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let made = Arc::new(AtomicUsize::new(0));
        timelines.uploads.prepare_with(Arc::new({
            let made = Arc::clone(&made);
            move |file, metadata, limit, progress| {
                if made.fetch_add(1, Ordering::SeqCst) == at {
                    let _ = held.lock().unwrap().recv();
                    if refused {
                        let why = format!("{} does not exist", names[at]);
                        return Err(crate::upload::NotReady::Reason(why));
                    }
                }
                crate::matrix::upload::prepare(file, metadata, limit, progress)
            }
        }));
        let waiting = (101..).zip(names).map(|(upload, name)| WaitingFile {
            upload,
            name: name.to_owned(),
            size: 3,
        });
        let waiting = waiting.collect();
        timelines.big_uploads.note_waiting(ROOM, waiting).await;
        timelines
            .handle(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 7,
                room_id: ROOM.to_owned(),
                files: names.map(in_memory).into(),
                caption: None,
                reply_to: None,
                noted: vec![101, 102, 103],
            })
            .await;
        timelines.settle_builds().await;
        let reaches = |count: Arc<AtomicUsize>, most: usize| async move {
            let there = async {
                while count.load(Ordering::SeqCst) < most {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), there)
                .await
                .expect("the send goes on");
        };
        reaches(Arc::clone(&made), at + 1).await;
        // Each file before it is told of, and its note gone: the next one begun says so.
        let (notes, forgets) = timelines.big_uploads.hold_notes().await;
        let so_far = forgets.load(Ordering::SeqCst);
        release.send(()).unwrap();
        reaches(forgets, so_far + 1).await;
        // Nothing is told of it as long as the note is there.
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                MatrixEvent::FileOfSend { at, .. } => told.push(at),
                MatrixEvent::FilesSent(_)
                | MatrixEvent::FilesNotSent { .. }
                | MatrixEvent::FilesPartlySent { .. } => panic!("answered before a stop"),
                _ => {}
            }
        }
        drop(timelines);
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.expect("an answer") {
                    MatrixEvent::FileOfSend { at, .. } => told.push(at),
                    answer @ (MatrixEvent::FilesSent(_)
                    | MatrixEvent::FilesNotSent { .. }
                    | MatrixEvent::FilesPartlySent { .. }) => return answer,
                    _ => {}
                }
            }
        })
        .await
        .expect("a send that was stopped is answered");
        assert_eq!(told, (0..at).collect::<Vec<_>>(), "refused: {refused}");
        assert_eq!(saying(&answer), saying(&owed));
        drop(notes);
        let cut = take_interrupted(&client, &AtomicBool::default()).await.0;
        let cut: Vec<&str> = cut.iter().map(|cut| cut.name.as_str()).collect();
        assert_eq!(cut, names[at..]);
    }
}

/// Of three files sent together the second is gone by the time its turn comes: the
/// others go, with the caption, and the user is told which one did not and why. It is
/// back in the composer, and what was begun there meanwhile is as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_file_that_is_refused_is_named_and_back_in_the_composer() {
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!refused:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    let (mut app, mut asked) = app_in(ROOM);
    let scratch = crate::upload::tests::Scratch::new("refused-later");
    let paths = ["one.txt", "two.txt", "three.txt"].map(|name| scratch.file(name, b"notes"));
    let pasted = paths.each_ref().map(|path| path.display().to_string());
    let typed = |app: &mut crate::app::App, text: &str| {
        for c in text.chars() {
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )));
        }
    };
    app.on_event(InputEvent::Paste(pasted.join("\n")));
    assert_eq!(app.attachments().len(), 3);
    typed(&mut app, "the caption");
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(app.attachments().is_empty());
    std::fs::remove_file(&paths[1]).unwrap();
    while let Ok(command) = asked.try_recv() {
        if matches!(command, MatrixCmd::SendFiles { .. }) {
            timelines.handle(command).await;
        }
    }
    timelines.settle_builds().await;
    typed(&mut app, "something new");
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let event = events.recv().await.expect("an answer");
            let done = matches!(event, MatrixEvent::FilesSent(_));
            assert!(!matches!(event, MatrixEvent::FilesNotSent { .. }));
            app.on_matrix(event);
            if done {
                break;
            }
        }
    })
    .await
    .expect("an answer in time");
    timelines.stop().await;
    let back: Vec<&str> = app
        .attachments()
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(back, ["two.txt"]);
    let told = app.toast.as_ref().map_or("", |(text, _)| text.as_str());
    assert_eq!(told, "two.txt does not exist. It is back in the composer");
    assert_eq!(app.composer.text(), "something new");
}

/// With the setting on none of several files goes if one is a picture whose metadata
/// cannot be removed, wherever it stands among them: all of them and the caption come
/// back. Pictures that can be cleaned go clean, from the disk as from memory; with the
/// setting off all go as they are.
#[tokio::test(flavor = "multi_thread")]
async fn no_file_of_a_send_goes_if_a_picture_among_them_cannot_be_cleaned() {
    use std::sync::{Arc, Mutex};

    use matrix_sdk_ui::timeline::AttachmentSource;

    use crate::files::Source;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent, OutgoingFile};
    use crate::picture_metadata::Metadata;
    use crate::picture_metadata::tests::{full, heic, tells};

    const ROOM: &str = "!clean:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    // What is made ready goes into the send queue as it is.
    let ready = Arc::new(Mutex::new(Vec::new()));
    timelines.uploads.prepare_with(Arc::new({
        let ready = Arc::clone(&ready);
        move |file, metadata, limit, progress| {
            let made = crate::matrix::upload::prepare(file, metadata, limit, progress);
            if let Ok((_, AttachmentSource::Data { bytes, .. }, ..)) = &made {
                ready.lock().unwrap().push(bytes.clone());
            }
            made
        }
    }));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;

    let scratch = crate::upload::tests::Scratch::new("metadata-send");
    let on_disk = |name: &str, bytes: &[u8]| OutgoingFile::from(scratch.file(name, bytes));
    let in_memory = |name: &str, bytes: &[u8]| {
        OutgoingFile::from(Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: bytes.into(),
            video: None,
            small: None,
        })
    };
    let photo = full(image::ImageFormat::Jpeg, 6);
    let refused = [
        vec![on_disk("IMG_1.heic", &heic())],
        vec![in_memory("IMG_1.heic", &heic())],
        vec![
            on_disk("photo.jpg", &photo),
            on_disk("notes.txt", b"notes"),
            on_disk("IMG_1.heic", &heic()),
        ],
        vec![
            in_memory("photo.jpg", &photo),
            in_memory("IMG_1.heic", &heic()),
            in_memory("notes.txt", b"notes"),
        ],
    ];
    let sends = refused.len() as u64;
    for (send, files) in (1..).zip(refused) {
        timelines
            .handle(MatrixCmd::SendFiles {
                send,
                room_id: ROOM.to_owned(),
                files,
                caption: Some(crate::format::parse("the caption")),
                reply_to: None,
                metadata: Metadata::Remove,
                noted: Vec::new(),
            })
            .await;
        let answer = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match events.recv().await.expect("an answer") {
                    MatrixEvent::FilesNotSent { send, reason } => return (send, reason),
                    MatrixEvent::FilesSent(_) => panic!("something was sent"),
                    MatrixEvent::FileOfSend { .. } => panic!("only a part was sent"),
                    _ => {}
                }
            }
        })
        .await
        .expect("an answer in time");
        let why = "Not sent, its metadata could not be removed: IMG_1.heic. Turn off \
                   Remove picture metadata to send it as it is";
        assert_eq!(answer, (send, why.to_owned()));
    }
    assert!(ready.lock().unwrap().is_empty());

    let clean = crate::picture_metadata::clean("photo.jpg", None, photo.clone()).unwrap();
    assert!(tells(&photo) && !tells(&clean));
    for (n, metadata, expected) in [(1, Metadata::Remove, &clean), (2, Metadata::Keep, &photo)] {
        timelines
            .handle(MatrixCmd::SendFiles {
                send: sends + n,
                room_id: ROOM.to_owned(),
                files: vec![
                    on_disk("photo.jpg", &photo),
                    in_memory("photo.jpg", &photo),
                    on_disk("notes.txt", b"notes"),
                ],
                caption: None,
                reply_to: None,
                metadata,
                noted: Vec::new(),
            })
            .await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match events.recv().await.expect("an answer") {
                    MatrixEvent::FilesSent(send) => return assert_eq!(send, sends + n),
                    MatrixEvent::FilesNotSent { reason, .. }
                    | MatrixEvent::FileOfSend {
                        result: Err(reason),
                        ..
                    } => panic!("{reason}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("an answer in time");
        let ready = std::mem::take(&mut *ready.lock().unwrap());
        assert!(ready == [&expected[..], &expected[..], b"notes"]);
    }
    timelines.stop().await;
}

/// Files that waited their turn behind a big upload, and now go on as a send, stay
/// noted as waiting until each reaches the send queue: the worker forgets each note
/// as its file gets there, and those left when the session ends meanwhile (the app
/// is told of those not sent; what it would say back reaches a worker that has left
/// the session). The next start tells of none of them: not the file that went, nor
/// those the app told of. A file still waiting stays noted. Before, the notes were
/// the app's to forget, too late at the end of a session: the next start told every
/// file of the send as not sent, the one that went too.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_waited_their_turn_are_not_told_as_not_sent_after_the_session_ends() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::matrix::big_upload::{WaitingFile, take_interrupted};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!waited:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    // The second file is made ready only once the test lets it: the session ends
    // while it waits.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let made = Arc::new(AtomicUsize::new(0));
    timelines.uploads.prepare_with(Arc::new({
        let made = Arc::clone(&made);
        move |file, metadata, limit, progress| {
            if made.fetch_add(1, Ordering::SeqCst) == 1 {
                let _ = held.lock().unwrap().recv();
            }
            crate::matrix::upload::prepare(file, metadata, limit, progress)
        }
    }));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let names = ["one.txt", "two.txt", "three.txt", "later.txt"];
    let waiting = names
        .iter()
        .zip(101..)
        .map(|(name, upload)| WaitingFile {
            upload,
            name: (*name).to_owned(),
            size: 3,
        })
        .collect();
    timelines.big_uploads.note_waiting(ROOM, waiting).await;
    let noted = |timelines: &crate::matrix::rooms::Timelines| -> Vec<String> {
        timelines
            .big_uploads
            .noted()
            .into_iter()
            .map(|(_, name)| name)
            .collect()
    };
    assert_eq!(noted(&timelines), names);
    let files = names[..3].iter().map(|name| in_memory(name)).collect();
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 6,
            room_id: ROOM.to_owned(),
            files,
            caption: None,
            reply_to: None,
            noted: vec![101, 102, 103],
        })
        .await;
    // The first is in the send queue once the second is being made ready: no longer
    // noted as waiting.
    tokio::time::timeout(Duration::from_secs(10), async {
        while made.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the second file is made ready");
    assert_eq!(noted(&timelines), ["two.txt", "three.txt", "later.txt"]);
    // The session ends (stopped, as after a soft logout, which keeps the store).
    timelines.stop().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::FilesPartlySent { send, from, .. }) => return (send, from),
                Some(MatrixEvent::FilesSent(_)) => panic!("not all of them were sent"),
                Some(MatrixEvent::FilesNotSent { .. }) => panic!("the first was sent"),
                Some(_) => {}
                None => panic!("no answer"),
            }
        }
    })
    .await
    .expect("files stopped part-way are answered");
    assert_eq!(answer, (6, 1));
    drop(timelines);
    let _ = release.send(());
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, ["later.txt"]);
}

/// A big upload under way is noted in the store of the login, so that one a
/// closed or killed page cut off is told of at the next start, once. One sent, or
/// put away by the user, is not; one that failed stays noted until it is put away.
#[tokio::test(flavor = "multi_thread")]
async fn a_big_upload_cut_off_is_told_at_the_next_start_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    use crate::files::PickedFile;
    use crate::matrix::big_upload::take_interrupted;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{BigUploadCmd, BigUploadState, MatrixCmd, MatrixEvent};

    const ROOM: &str = "!big:localhost";
    // How the server takes the file: 0 takes it, 1 never answers, 2 refuses it.
    let taking = Arc::new(AtomicU8::new(0));
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new({
            let taking = Arc::clone(&taking);
            move |request| {
                let path = request.path.as_str();
                if request.method == "GET" && path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "no" }).to_string(),
                    ));
                }
                if path.ends_with("/media/config") {
                    return Some(fake::Reply::Json(
                        serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                    ));
                }
                if request.method != "POST" || !path.ends_with("/media/v3/upload") {
                    return None;
                }
                Some(match taking.load(Ordering::SeqCst) {
                    0 => fake::Reply::Json(
                        serde_json::json!({ "content_uri": "mxc://localhost/big" }).to_string(),
                    ),
                    1 => fake::Reply::Never,
                    _ => fake::Reply::Status(
                        403,
                        serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "no" }).to_string(),
                    ),
                })
            }
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let start = |upload: u64, name: &str| {
        MatrixCmd::BigUpload(BigUploadCmd::Start {
            metadata: crate::picture_metadata::Metadata::Keep,
            upload,
            attempt: 1,
            room_id: ROOM.to_owned(),
            file: PickedFile::from_bytes(name, "application/pdf", vec![7; 1000]),
            caption: None,
            reply_to: None,
        })
    };
    // Waits for upload `upload` to be where `at` says.
    async fn until(
        events: &mut crate::matrix::MatrixEventRx,
        upload: u64,
        at: impl Fn(&BigUploadState) -> bool,
    ) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::BigUpload(update))
                        if update.upload == upload && at(&update.state) =>
                    {
                        return;
                    }
                    Some(_) => {}
                    None => panic!("no answer"),
                }
            }
        })
        .await
        .expect("the upload gets there");
    }

    // Sent.
    timelines.handle(start(1, "one.pdf")).await;
    until(&mut events, 1, |state| *state == BigUploadState::Sent).await;
    // Refused by the server, and not put away.
    taking.store(2, Ordering::SeqCst);
    timelines.handle(start(2, "two.pdf")).await;
    until(&mut events, 2, |state| {
        matches!(state, BigUploadState::Failed(_))
    })
    .await;
    // On its way, and cancelled.
    taking.store(1, Ordering::SeqCst);
    timelines.handle(start(3, "three.pdf")).await;
    until(&mut events, 3, |state| {
        matches!(state, BigUploadState::Uploading { .. })
    })
    .await;
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 3 }))
        .await;
    // Refused, then put away by the user (the app cancels it).
    taking.store(2, Ordering::SeqCst);
    timelines.handle(start(5, "five.pdf")).await;
    until(&mut events, 5, |state| {
        matches!(state, BigUploadState::Failed(_))
    })
    .await;
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 5 }))
        .await;
    // On its way when the session ends.
    taking.store(1, Ordering::SeqCst);
    timelines.handle(start(4, "four.pdf")).await;
    until(&mut events, 4, |state| {
        matches!(state, BigUploadState::Uploading { .. })
    })
    .await;
    drop(timelines);

    // The next start: what did not go, by room, name and size.
    let (told, more) = take_interrupted(&client, &std::sync::atomic::AtomicBool::default()).await;
    assert_eq!(more, 0);
    assert_eq!(
        told.iter()
            .map(|cut| (cut.room_id.as_str(), cut.name.as_str(), cut.size))
            .collect::<Vec<_>>(),
        [(ROOM, "two.pdf", 1000), (ROOM, "four.pdf", 1000)]
    );
    // Once the app has told of them, nothing more.
    let (answers, _) = crate::matrix::matrix_event_channel();
    crate::matrix::big_upload::BigUploads::new(client.clone(), answers)
        .told()
        .await;
    assert!(
        take_interrupted(&client, &std::sync::atomic::AtomicBool::default())
            .await
            .0
            .is_empty()
    );
}

/// A big upload is noted as under way before the worker takes its next command (a
/// cancel, say), under its file's own name only: one thread, so the upload's task
/// has not run yet when that is looked at. Before, its task noted it, which could
/// come after the cancel had removed the note, and the note stayed.
#[tokio::test]
async fn a_big_upload_is_noted_under_a_clean_name_before_it_starts() {
    use crate::files::PickedFile;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{BigUploadCmd, MatrixCmd};

    const ROOM: &str = "!noted:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            let path = request.path.as_str();
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "no" }).to_string(),
                ));
            }
            if path.ends_with("/media/config") {
                return Some(fake::Reply::Json(
                    serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                ));
            }
            (request.method == "POST" && path.ends_with("/media/v3/upload"))
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Start {
            metadata: crate::picture_metadata::Metadata::Keep,
            upload: 1,
            attempt: 1,
            room_id: ROOM.to_owned(),
            file: PickedFile::from_bytes(
                "../../dir/clip\u{7}.pdf",
                "application/pdf",
                vec![7; 1000],
            ),
            caption: None,
            reply_to: None,
        }))
        .await;
    assert_eq!(timelines.big_uploads.noted(), [(1, "clip.pdf".to_owned())]);
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }))
        .await;
    assert!(timelines.big_uploads.noted().is_empty());
    timelines.stop().await;
}

/// A file on its way shows in the room at once as ours and being sent, with how much
/// of it has gone (what the line under it is made from), and nothing of its message
/// goes out before the file is up. The stand-in server takes the upload and never
/// answers, so the file stays on its way for as long as the test looks.
/// (`upload::tests::on_a_server::files_are_sent_and_arrive` cannot ask this of a real
/// server: a small file can be up and its message sent between two looks at the room,
/// and the interface is only shown the room as it is at each look.)
#[tokio::test(flavor = "multi_thread")]
async fn a_file_on_its_way_shows_as_being_sent_with_how_much_has_gone() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use crate::model::{ItemRef, SendState};

    const ROOM: &str = "!upload:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            let path = request.path.as_str();
            // The room is not encrypted: sending asks before it sends.
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "not found" })
                        .to_string(),
                ));
            }
            if path.ends_with("/media/config") {
                return Some(fake::Reply::Json(
                    serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                ));
            }
            // The file is taken, and never answered for. (Not the keys, which are
            // uploaded too.)
            (request.method == "POST" && path.ends_with("/media/v3/upload"))
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;

    // More than one piece of the SDK's (8 KiB each): it tells how far it is after each.
    let scratch = crate::upload::tests::Scratch::new("on-its-way");
    let path = scratch.file("notes.txt", &[b'n'; 20_000]);
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 7,
            room_id: ROOM.to_owned(),
            files: vec![path.into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        })
        .await;
    let is_ours =
        |m: &crate::model::Message| m.file.as_ref().is_some_and(|f| f.name == "notes.txt");
    // All of it went to the server, which has not answered: how it stays.
    let all_gone = |m: &crate::model::Message| {
        m.upload
            .is_some_and(|(sent, total)| total > 0 && sent == total)
    };
    let mut handed_on = false;
    let mut on_its_way = None;
    tokio::time::timeout(Duration::from_secs(15), async {
        while !handed_on || on_its_way.is_none() {
            match events.recv().await {
                // The file was read and handed to the send queue, which keeps it
                // from here on.
                Some(MatrixEvent::FilesSent(7)) => handed_on = true,
                Some(MatrixEvent::FilesNotSent { reason, .. }) => panic!("{reason}"),
                Some(MatrixEvent::ActionFailed(reason)) => panic!("{reason}"),
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation: 1,
                    messages,
                    ..
                }) if room_id == ROOM && messages.iter().any(|m| is_ours(m) && all_gone(m)) => {
                    on_its_way = Some(messages);
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("the file never showed as on its way");
    let messages = on_its_way.unwrap();
    let file = messages.iter().find(|m| is_ours(m)).unwrap();
    assert_eq!(file.state, SendState::Sending);
    assert!(file.own);
    assert!(matches!(file.item, Some(ItemRef::Transaction(_))));
    assert_eq!(file.upload, Some((20_000, 20_000)));
    assert_eq!(messages.iter().filter(|m| is_ours(m)).count(), 1);
    // The file went to the server; its message waits for it. Waited for: the SDK
    // counts a piece as gone when it hands it to the connection, and the stand-in
    // server notes a request once it has read all of it, so the room can show the
    // whole file gone a moment before the server has it noted.
    let uploaded = |r: &fake::Request| r.method == "POST" && r.path.ends_with("/media/v3/upload");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !server.requests().iter().any(uploaded) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the file never reached the server");
    assert!(
        !server
            .requests()
            .iter()
            .any(|r| r.method == "PUT" && r.path.contains("/send/")),
        "the message went out before its file"
    );
}
