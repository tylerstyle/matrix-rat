//! Files sent through the worker to a homeserver, and how they arrive (`--ignored`).
//! `scripts/dev-homeserver.sh` starts one.

use std::time::Duration;

use matrix_sdk::ruma::UInt;

use crate::files::Source;
use crate::matrix::upload::{OutgoingFile, VoiceMeta};
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::model::{ImageSource, ItemRef, SendState};
use crate::paths::Paths;
use crate::picture_metadata::Metadata;
use crate::upload;

/// Sends a text file and a picture through the worker and waits until the server
/// has them: as a file and a picture message with the right name, size, caption
/// and pixel size, and with content that can be fetched back. How a file looks
/// while it is on its way (being sent, and how much has gone) is not asked here:
/// a small file can be up and its message sent between two looks at the room, and
/// the interface is only shown the room as it is at each look. A stand-in server
/// that never finishes the upload asks it
/// (`rooms::tests::a_file_on_its_way_shows_as_being_sent_with_how_much_has_gone`).
/// Setup as for the other end-to-end tests:
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn files_are_sent_and_arrive() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-upload-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    let text_name = format!("notes-{}.txt", std::process::id());
    let text_content = format!("some notes\nfrom test run {}\n", std::process::id());
    let picture_name = format!("palette-{}.png", std::process::id());
    let mut png = Vec::new();
    crate::images::demo_picture(1200, 700)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let text_path = root.join(&text_name);
    let picture_path = root.join(&picture_name);
    std::fs::write(&text_path, &text_content).unwrap();
    std::fs::write(&picture_path, &png).unwrap();
    let caption = format!("the caption {}", std::process::id());

    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut room_id = None;
        let mut limit = None;
        let mut refused = None;
        let mut fetched = false;
        let mut whole = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::FileOfSend {
                    result: Err(err), ..
                }
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::UploadLimit(bytes) => limit = Some(bytes),
                MatrixEvent::FilesNotSent { reason, .. } => refused = Some(reason),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        // First a batch whose first file is gone: the caption was
                        // meant for that one, so the second file must not go either.
                        handle.send(MatrixCmd::SendFiles {
                            metadata: Metadata::Keep,
                            send: 0,
                            room_id: room.id.clone(),
                            files: vec![root.join("gone.txt").into(), text_path.clone().into()],
                            caption: Some(crate::format::parse("for the file that is gone")),
                            reply_to: None,
                            noted: Vec::new(),
                        });
                        let command = MatrixCmd::SendFiles {
                            metadata: Metadata::Keep,
                            send: 0,
                            room_id: room.id.clone(),
                            files: vec![text_path.clone().into(), picture_path.clone().into()],
                            caption: Some(crate::format::parse(&format!("**{caption}**"))),
                            reply_to: None,
                            noted: Vec::new(),
                        };
                        // Neither the paths nor the caption may reach a log.
                        let debug = format!("{command:?}");
                        assert!(!debug.contains("notes-") && !debug.contains(&caption));
                        handle.send(command);
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } => {
                    let file = messages
                        .iter()
                        .find(|m| m.file.as_ref().is_some_and(|f| f.name == text_name));
                    let picture = messages
                        .iter()
                        .find(|m| m.image.as_ref().is_some_and(|i| i.name == picture_name));
                    let (Some(file), Some(picture)) = (file, picture) else {
                        continue;
                    };
                    let sent = |m: &crate::model::Message| {
                        m.state == SendState::Sent
                            && m.own
                            && matches!(m.item, Some(ItemRef::Event(_)))
                    };
                    if !sent(file) || !sent(picture) || fetched {
                        continue;
                    }
                    // Once only: the batch that could not start sent nothing. For a
                    // moment the SDK can show the local copy beside the one the server
                    // sent back (two of its tasks bring them); it drops the local one
                    // once the send is confirmed. So the copies are counted when none
                    // is still a local one: a second send would still be two.
                    let copies: Vec<_> = messages
                        .iter()
                        .filter(|m| m.file.as_ref().is_some_and(|f| f.name == text_name))
                        .collect();
                    if copies.iter().any(|m| !sent(m)) {
                        continue;
                    }
                    assert_eq!(copies.len(), 1);
                    // The file: name, size, and the caption went with it (the first).
                    let attached = file.file.as_ref().unwrap();
                    assert_eq!(attached.size, Some(text_content.len() as u64));
                    assert!(attached.key.starts_with("mxc://"));
                    assert!(file.body.contains(&text_name), "{}", file.body);
                    assert!(file.body.contains(&caption), "{}", file.body);
                    // The picture: size in bytes and pixels, a small version, no caption.
                    let image = picture.image.as_ref().unwrap();
                    assert_eq!(image.size, Some(png.len() as u64));
                    assert_eq!(image.dimensions, Some((1200, 700)));
                    assert_eq!(image.caption, None);
                    let ImageSource::Matrix(media) = &image.source else {
                        panic!("not a Matrix source");
                    };
                    assert!(media.thumbnail.is_some(), "no small version was sent");
                    assert!(image.blurhash.is_some(), "no blurred preview was sent");
                    // In the order they were attached.
                    let position = |wanted: &crate::model::Message| {
                        messages.iter().position(|m| m.id == wanted.id).unwrap()
                    };
                    assert!(position(file) < position(picture));
                    fetched = true;
                    handle.send(MatrixCmd::FetchImage {
                        key: image.key.clone(),
                        media: media.clone(),
                        size: image.size,
                        full: true,
                        max_pixels: None,
                    });
                }
                MatrixEvent::Image {
                    full: true, result, ..
                } => {
                    let decoded = result.expect("the sent picture could not be loaded");
                    whole = Some(decoded.original);
                }
                _ => {}
            }
            if whole.is_some() && limit.is_some() {
                return (whole, limit, refused);
            }
        }
    };
    let (whole, limit, refused) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the sent files");
    assert_eq!(refused.as_deref(), Some("gone.txt does not exist"));
    assert_eq!(whole, Some((1200, 700)));
    assert!(limit.is_some_and(|bytes| bytes > 0));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Files the browser holds in memory (`Source::Bytes`, web phase 2 step 8) go out
/// as files read from disk do: a text file and a picture, under the names they
/// are shown with (the folder a browser may put before them is dropped), with
/// their size, the picture's pixel size and a small version, and content that can
/// be fetched back. Setup as for [`files_are_sent_and_arrive`].
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn files_from_bytes_are_sent_and_arrive() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-upload-bytes-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    // Nothing of these is on disk: they are bytes, as the browser hands them over.
    let text_name = format!("memo-{}.txt", std::process::id());
    let text_content = format!(
        "a memo held in memory\nby test run {}\n",
        std::process::id()
    );
    let picture_name = format!("sketch-{}.png", std::process::id());
    let png = crate::upload::tests::png(1200, 700);
    let bytes = |name: String, mime: &str, data: &[u8]| -> OutgoingFile {
        Source::Bytes {
            name,
            mime: mime.to_owned(),
            data: data.into(),
            video: None,
            small: None,
        }
        .into()
    };
    let files = vec![
        bytes(
            format!("Documents/{text_name}"),
            "text/plain",
            text_content.as_bytes(),
        ),
        // No type from the browser: the content tells.
        bytes(picture_name.clone(), "", &png),
    ];
    let caption = format!("the bytes caption {}", std::process::id());

    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut room_id = None;
        let mut files = Some(files);
        let mut fetched = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::FileOfSend {
                    result: Err(err), ..
                }
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::FilesNotSent { reason, .. } => panic!("not sent: {reason}"),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        let files = files.take().unwrap();
                        let listed = format!("{files:?}");
                        let command = MatrixCmd::SendFiles {
                            metadata: Metadata::Keep,
                            send: 0,
                            room_id: room.id.clone(),
                            files,
                            caption: Some(crate::format::parse(&caption)),
                            reply_to: None,
                            noted: Vec::new(),
                        };
                        // Neither the names, the content nor the caption may reach
                        // a log.
                        let debug = format!("{command:?} {listed}");
                        assert!(!debug.contains("memo-") && !debug.contains("sketch-"));
                        assert!(!debug.contains("held in memory") && !debug.contains(&caption));
                        handle.send(command);
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } => {
                    let file = messages
                        .iter()
                        .find(|m| m.file.as_ref().is_some_and(|f| f.name == text_name));
                    let picture = messages
                        .iter()
                        .find(|m| m.image.as_ref().is_some_and(|i| i.name == picture_name));
                    let (Some(file), Some(picture)) = (file, picture) else {
                        continue;
                    };
                    let sent = |m: &crate::model::Message| {
                        m.state == SendState::Sent
                            && m.own
                            && matches!(m.item, Some(ItemRef::Event(_)))
                    };
                    if !sent(file) || !sent(picture) || fetched {
                        continue;
                    }
                    let attached = file.file.as_ref().unwrap();
                    assert_eq!(attached.size, Some(text_content.len() as u64));
                    assert!(attached.key.starts_with("mxc://"));
                    assert!(file.body.contains(&caption), "{}", file.body);
                    let image = picture.image.as_ref().unwrap();
                    assert_eq!(image.size, Some(png.len() as u64));
                    assert_eq!(image.dimensions, Some((1200, 700)));
                    let ImageSource::Matrix(media) = &image.source else {
                        panic!("not a Matrix source");
                    };
                    assert!(media.thumbnail.is_some(), "no small version was sent");
                    fetched = true;
                    handle.send(MatrixCmd::FetchImage {
                        key: image.key.clone(),
                        media: media.clone(),
                        size: image.size,
                        full: true,
                        max_pixels: None,
                    });
                }
                MatrixEvent::Image {
                    full: true, result, ..
                } => {
                    let decoded = result.expect("the sent picture could not be loaded");
                    return decoded.original;
                }
                _ => {}
            }
        }
    };
    let whole = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the files sent from bytes");
    assert_eq!(whole, (1200, 700));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Sends a small file as a voice message through the worker and waits until the
/// server has it: the event says it is a voice message, how long it is and how
/// loud along the way, under the fixed name; and this app reads it back as one.
/// Setup as for [`files_are_sent_and_arrive`].
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_voice_message_is_sent_and_read_back_as_one() {
    use crate::model::{AudioMeta, MediaKind};

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-voice-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    // Not a real sound: nothing plays it here. Named as a recording would be.
    let recorded_name = format!("voice-{:016x}.ogg", std::process::id());
    let sound: Vec<u8> = b"OggS"
        .iter()
        .copied()
        .chain((0..3000u32).map(|n| (n % 251) as u8))
        .collect();
    let path = root.join(&recorded_name);
    std::fs::write(&path, &sound).unwrap();
    // Earlier runs may have left voice messages in the room: this one is known by
    // its caption.
    let caption = format!("the voice caption {}", std::process::id());
    let duration = Duration::from_millis(2_500);
    let waveform: Vec<u16> = vec![0, 128, 512, 1000, 1024, 300];

    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut room_id: Option<String> = None;
        let mut arrived: Option<crate::model::Message> = None;
        let mut asked = 0u64;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::FileOfSend {
                    result: Err(err), ..
                }
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::FilesNotSent { reason, .. } => panic!("{reason}"),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        let command = MatrixCmd::SendFiles {
                            metadata: Metadata::Keep,
                            send: 1,
                            room_id: room.id.clone(),
                            files: vec![OutgoingFile {
                                source: Source::Path(path.clone()),
                                voice: Some(VoiceMeta {
                                    duration,
                                    waveform: waveform.clone(),
                                }),
                            }],
                            caption: Some(crate::format::parse(&caption)),
                            reply_to: None,
                            noted: Vec::new(),
                        };
                        assert_eq!(format!("{command:?}"), "SendFiles(1 files, 1 voice)");
                        handle.send(command);
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } if arrived.is_none() => {
                    let found = messages.iter().find(|m| {
                        m.body.contains(&caption)
                            && m.state == SendState::Sent
                            && m.own
                            && matches!(m.item, Some(ItemRef::Event(_)))
                    });
                    if let (Some(message), Some(room_id)) = (found, &room_id) {
                        arrived = Some(message.clone());
                        asked += 1;
                        handle.send(MatrixCmd::FetchSource {
                            request: asked,
                            room_id: room_id.clone(),
                            item: message.item.clone().unwrap(),
                        });
                    }
                }
                MatrixEvent::Source { request, result } if request == asked => match result {
                    Ok(source) => return (arrived.unwrap(), *source),
                    // Sent, but the event itself has not come back from the
                    // server yet: asked again shortly.
                    Err(_) => {
                        let (Some(message), Some(room_id)) = (&arrived, &room_id) else {
                            panic!("a source nobody asked for");
                        };
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        asked += 1;
                        handle.send(MatrixCmd::FetchSource {
                            request: asked,
                            room_id: room_id.clone(),
                            item: message.item.clone().unwrap(),
                        });
                    }
                },
                _ => {}
            }
        }
    };
    let (message, source) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the voice message");

    // The event as the server has it (in an encrypted room: as it was decrypted).
    assert_ne!(source.kind, crate::matrix::SourceKind::Encrypted);
    assert!(!source.cut);
    assert!(
        !source.json.contains(&recorded_name),
        "the name of the recording went along"
    );
    let event: serde_json::Value = serde_json::from_str(&source.json).unwrap();
    let content = &event["content"];
    assert_eq!(content["msgtype"], "m.audio");
    assert!(
        content["org.matrix.msc3245.voice"].is_object(),
        "not marked as a voice message"
    );
    let details = &content["org.matrix.msc1767.audio"];
    assert_eq!(details["duration"], 2_500);
    assert_eq!(
        details["waveform"],
        serde_json::json!([0, 128, 512, 1000, 1024, 300])
    );
    assert_eq!(content["info"]["duration"], 2_500);
    assert_eq!(content["info"]["mimetype"], "audio/ogg");
    assert_eq!(content["info"]["size"], sound.len());
    assert_eq!(content["filename"], "voice-message.ogg");
    assert_eq!(content["body"], caption.as_str());

    // And as this app shows it.
    let attached = message.file.as_ref().expect("no attachment");
    assert_eq!(attached.kind, MediaKind::Voice);
    assert_eq!(attached.name, "voice-message.ogg");
    assert_eq!(attached.size, Some(sound.len() as u64));
    // That the file is on the server is not asked here: the event is only sent
    // once the upload is done, and fetching the file back would be answered from
    // this device's own copy, which the send queue keeps.
    assert_eq!(
        attached.audio.as_deref(),
        Some(&AudioMeta {
            duration: Some(duration),
            waveform: waveform.clone(),
            mime: Some("audio/ogg".to_owned()),
        })
    );
    assert!(message.is_playable());
    assert!(message.body.contains("🎤"), "{}", message.body);

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// With the metadata of pictures removed, what another user gets in an encrypted room
/// is the cleaned file to the byte, and the message tells of that file: its type, its
/// size, its pixels as they are seen. Of a text file and a picture that cannot be
/// cleaned (an iPhone's HEIC) neither arrives: a file sent after them is the next thing
/// in the room. On two accounts of its own (so the server has to let them register):
/// `cargo test another_user_gets_a_picture -- --ignored` against
/// `scripts/dev-homeserver.sh`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn another_user_gets_a_picture_without_its_metadata_and_nothing_of_a_refused_send() {
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::room::MessagesOptions;
    use matrix_sdk::ruma::UserId;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use serde_json::{Value, json};

    use crate::matrix::verify::tests::{
        accept_invitations, first_device, new_account, plain_login, wait_for,
    };
    use crate::picture_metadata::tests::{full, heic, tells};

    let (name, password) = new_account("ratcleaner").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (account, mut events) = first_device(&root, &name, &password).await;
    let (reader_name, reader_password) = new_account("ratcleanreader").await;
    let (reader, reader_sync) = plain_login(&reader_name, &reader_password).await;
    let server_name = reader.user_id().unwrap().server_name();
    let account_id = UserId::parse(format!("@{name}:{server_name}")).unwrap();

    let mut create = CreateRoom::new();
    create.name = Some("picture metadata test".to_owned());
    create.invite = vec![account_id];
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = reader.create_room(create).await.expect("room");
    let room_id = room.room_id().to_string();
    accept_invitations(&account, &mut events, &[room_id.clone()].into()).await;
    account.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });

    // A photo taken with the camera on its side, with the place and all else in it.
    let photo = full(image::ImageFormat::Jpeg, 6);
    let clean = crate::picture_metadata::clean("photo.jpg", None, photo.clone()).unwrap();
    assert!(tells(&photo) && !tells(&clean) && clean.len() < photo.len());
    let on_disk = |name: &str, bytes: &[u8]| -> OutgoingFile {
        let path = root.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.into()
    };
    let send = |send, files| {
        account.send(MatrixCmd::SendFiles {
            metadata: Metadata::Remove,
            send,
            room_id: room_id.clone(),
            files,
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        });
    };
    send(1, vec![on_disk("photo.jpg", &photo)]);
    wait_for(&mut events, "the photo taken for sending", |event| {
        if let MatrixEvent::FilesNotSent { reason, .. } = event {
            panic!("{reason}");
        }
        matches!(event, MatrixEvent::FilesSent(1))
    })
    .await;
    send(
        2,
        vec![
            on_disk("before.txt", b"goes with the picture or not at all"),
            on_disk("IMG_1.heic", &heic()),
        ],
    );
    let mut refused = None;
    wait_for(&mut events, "the refusal", |event| {
        assert!(!matches!(event, MatrixEvent::FilesSent(_)), "it was sent");
        if let MatrixEvent::FilesNotSent { send: 2, reason } = event {
            refused = Some(reason.clone());
        }
        refused.is_some()
    })
    .await;
    assert_eq!(
        refused.unwrap(),
        upload::picture_not_sent("IMG_1.heic", upload::METADATA_STAYS)
    );
    send(3, vec![on_disk("after.txt", b"the next one")]);

    // The messages of the room as the reader has them, the oldest first, once the last
    // one is there and all of them can be read.
    let reading = async {
        loop {
            let mut options = MessagesOptions::backward();
            options.limit = UInt::from(100u32);
            let found = room.messages(options).await.unwrap().chunk;
            let messages: Vec<Value> = found
                .iter()
                .rev()
                .map(|event| serde_json::from_str(event.raw().json().get()).unwrap())
                .filter(|event: &Value| {
                    let kind = event["type"].as_str().unwrap_or_default();
                    ["m.room.message", "m.room.encrypted"].contains(&kind)
                })
                .collect();
            let readable = messages.iter().all(|m| m["type"] == "m.room.message");
            let last = messages.last().map(|m| &m["content"]["body"]);
            if readable && last == Some(&json!("after.txt")) {
                return messages;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let messages = tokio::time::timeout(Duration::from_secs(60), reading)
        .await
        .expect("the reader has the last file");
    let names: Vec<&Value> = messages.iter().map(|m| &m["content"]["body"]).collect();
    assert_eq!(names, ["photo.jpg", "after.txt"]);

    let content = &messages[0]["content"];
    assert_eq!(content["msgtype"], "m.image");
    assert!(content.get("url").is_none(), "not encrypted: {content}");
    let info = &content["info"];
    assert_eq!(info["mimetype"], "image/jpeg");
    assert_eq!(info["size"], clean.len());
    // 40 x 24 as it is stored.
    assert_eq!((&info["w"], &info["h"]), (&json!(24), &json!(40)));
    let downloaded = async |file: &Value| -> Vec<u8> {
        let file = serde_json::from_value(file.clone()).expect("an encrypted file");
        let request = MediaRequestParameters {
            source: MediaSource::Encrypted(Box::new(file)),
            format: MediaFormat::File,
        };
        let media = reader.media();
        media.get_media_content(&request, false).await.unwrap()
    };
    let arrived = downloaded(&content["file"]).await;
    assert!(arrived == clean, "another file than the cleaned one");
    if info["thumbnail_file"].is_object() {
        assert!(!tells(&downloaded(&info["thumbnail_file"]).await));
    }

    account.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    reader_sync.abort();
    let _ = room.leave().await;
    let _ = reader.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
