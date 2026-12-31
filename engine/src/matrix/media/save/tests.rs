use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::room::MediaSource;

use super::to_download;
use crate::files::{self, Content, SaveTo, Saved};
use crate::images;
use crate::locks::lock_or_recover;
use crate::matrix::MatrixEvent;
use crate::matrix::media::Media;
use crate::matrix::media::decrypt::DECRYPT_CHUNK;
use crate::matrix::media::pieces::Checked;
use crate::matrix::media::source::Downloaded;
use crate::matrix::media::tests::{Files, serve_with};
use crate::model::Attachment;

/// An encrypted file is saved and played only with its check sum, and says what it
/// says today when that does not fit.
#[tokio::test(flavor = "multi_thread")]
async fn a_tampered_file_is_neither_saved_nor_played_in_the_browser() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let plain: Vec<u8> = (0..DECRYPT_CHUNK + 500).map(|n| (n % 251) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let size = secret.len() as u64;
    let client = serve_with(Arc::default(), secret).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, tx);
    let file = |name: &str| Attachment {
        key: name.to_owned(),
        name: "clip.mp4".to_owned(),
        kind: crate::model::MediaKind::Video,
        source: Box::new(MediaSource::Encrypted(Box::new(EncryptedFile::new(
            format!("mxc://example.org/{name}").into(),
            keys.encryption_info.clone(),
            keys.hashes.clone(),
        )))),
        size: Some(size),
        mime: Some("video/mp4".to_owned()),
        audio: None,
        gif_loop: false,
    };
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };

    for (name, comes) in [("secret", true), ("tampered", false)] {
        media.save(file(name), SaveTo::Download, false, None);
        let MatrixEvent::FileSaved { result, .. } = next().await else {
            panic!("not the answer to a save");
        };
        media.fetch_video(7, file(name), files::LARGE_FILE);
        let MatrixEvent::VideoFetched { result: video, .. } = next().await else {
            panic!("not the answer to a video");
        };
        if comes {
            let Ok(Saved::Bytes { data, .. }) = result else {
                panic!("expected Saved::Bytes, got {result:?}");
            };
            assert!(matches!(data, Content::Held(_)));
            assert!(data.to_vec() == plain);
            assert!(video.unwrap().to_vec() == plain);
        } else {
            assert_eq!(result, Err("the download failed".to_owned()));
            assert_eq!(video, Err(crate::video::FetchError::Failed));
        }
    }
}

/// A download is of the page's own origin, so its type goes by the app's rules and not
/// by the sender's word, however it came: a page or a drawing with a script in it is
/// bytes to save.
#[test]
fn a_file_that_says_it_is_a_page_gets_no_type_a_browser_would_run() {
    let page = b"<html><script>alert(1)</script></html>".to_vec();
    let drawing = b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>".to_vec();
    // JPEG magic and nothing behind it.
    let no_photo = [&[0xff, 0xd8, 0xff][..], &page].concat();
    for says in [
        "text/html",
        "image/svg+xml",
        "application/xhtml+xml",
        "audio/html",
        "TEXT/HTML; charset=utf-8",
    ] {
        for (name, bytes) in [
            ("invoice.html", &page),
            ("invoice.htm", &page),
            ("drawing.svg", &drawing),
            ("photo", &no_photo),
            ("photo.html", &no_photo),
            // By these names nothing is known: they read as text, and are called that,
            // or bytes if the sender calls them a sound of that kind.
            ("invoice", &page),
            ("invoice.xhtml", &page),
        ] {
            let as_text = matches!(name, "invoice" | "invoice.xhtml") && says != "audio/html";
            let expected = if as_text {
                "text/plain"
            } else {
                "application/octet-stream"
            };
            for downloaded in [
                Downloaded::Kept(bytes.clone()),
                Downloaded::Checked(Checked::of(bytes)),
            ] {
                let Ok(Saved::Bytes { mime, .. }) =
                    to_download(name, Some(says), downloaded, files::LARGE_FILE)
                else {
                    panic!("not a download");
                };
                assert_eq!(mime, expected, "{name} says {says}");
            }
        }
    }
}

/// A photo's header can lie behind hundreds of kilobytes of what the camera wrote, and
/// what looks like text at first can be anything: the type of a file that came in
/// pieces is the one its bytes give.
#[tokio::test(flavor = "multi_thread")]
async fn the_type_of_a_download_goes_by_more_than_its_first_bytes() {
    let mut photo = Vec::new();
    images::demo_picture(8, 8)
        .write_to(
            &mut std::io::Cursor::new(&mut photo),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    // Behind the start of the image: segments of 60 kB for the app that made it.
    let mut segment = vec![0xff, 0xef, 0xea, 0x60];
    segment.resize(2 + 60_000, b'x');
    let padding = segment.repeat(5);
    photo.splice(2..2, padding);
    let mut binary = vec![b'a'; 5000];
    binary.push(0);

    for (bytes, expected) in [(photo, "image/jpeg"), (binary, "application/octet-stream")] {
        assert_eq!(crate::upload::download_mime("IMG", &bytes, None), expected);
        let client = serve_with(Arc::default(), bytes.clone()).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, tx);
        let file = Attachment {
            key: "file".to_owned(),
            name: "IMG".to_owned(),
            kind: crate::model::MediaKind::File,
            source: Box::new(MediaSource::Plain("mxc://example.org/secret".into())),
            size: None,
            mime: Some("text/html".to_owned()),
            audio: None,
            gif_loop: false,
        };
        media.save(file, SaveTo::Download, false, None);
        let event = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap();
        let Some(MatrixEvent::FileSaved {
            result: Ok(Saved::Bytes { mime, data, .. }),
            ..
        }) = event
        else {
            panic!("not a download");
        };
        assert_eq!(mime, expected);
        assert!(data.to_vec() == bytes);
    }
}

#[test]
fn a_download_gets_a_clean_name_a_safe_type_and_keeps_the_limit() {
    let mut png = Vec::new();
    images::demo_picture(8, 8)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let limit = files::LARGE_FILE;
    let kept = |name: &str, hint: Option<&str>, bytes: Vec<u8>, limit: u64| {
        to_download(name, hint, Downloaded::Kept(bytes), limit)
    };
    let Saved::Bytes { name, mime, data } =
        kept("../../.hidden/photo", None, png.clone(), limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(name, "photo");
    assert_eq!(mime, "image/png");
    assert_eq!(data.to_vec(), png);

    let Saved::Bytes { name, mime, data } = kept(
        "../dir/voice\x1b[31m",
        Some("audio/ogg"),
        vec![0, 1, 2, 3],
        limit,
    )
    .expect("under limit") else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(name, "voice[31m");
    assert_eq!(mime, "audio/ogg");
    assert_eq!(data.to_vec(), [0, 1, 2, 3]);

    // Active document types are downgraded to application/octet-stream so a download
    // Blob never holds scriptable HTML/SVG/XML in our origin (M1).
    for (raw, body) in [
        (
            "invoice.html",
            b"<html><script>alert(1)</script></html>".as_slice(),
        ),
        ("x.svg", b"<svg onload=alert(1)/>".as_slice()),
        ("x.xml", b"<?xml version=\"1.0\"?><root/>".as_slice()),
    ] {
        let Saved::Bytes { mime, .. } = kept(raw, None, body.to_vec(), limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "application/octet-stream", "{raw}");
    }
    // A non-audio or wildcard hint from the sender is ignored (M1).
    let Saved::Bytes { mime, .. } =
        kept("voice", Some("text/html"), vec![0, 1, 2, 3], limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "application/octet-stream");
    let Saved::Bytes { mime, .. } =
        kept("voice", Some("audio/*"), vec![0, 1, 2, 3], limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "application/octet-stream");
    // A type that is neither audio nor active: only the audio check keeps it out.
    let Saved::Bytes { mime, .. } =
        kept("voice", Some("application/pdf"), vec![0, 1, 2, 3], limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "application/octet-stream");
    // An audio type is taken whatever its case, spaces and parameters.
    let Saved::Bytes { mime, .. } = kept(
        "voice",
        Some(" AUDIO/OGG; codecs=opus "),
        vec![0, 1, 2, 3],
        limit,
    )
    .expect("under limit") else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "audio/ogg");

    // Weak magic-byte prefixes in text files do not win over the extension (L1).
    for (raw, body) in [
        ("priorities.txt", b"P1 - fix login\n".as_slice()),
        ("bmw.txt", b"BMW service log\n".as_slice()),
    ] {
        let Saved::Bytes { mime, .. } = kept(raw, None, body.to_vec(), limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "text/plain", "{raw}");
    }

    let err = kept(
        "../secret/huge.bin",
        None,
        vec![0u8; files::LARGE_FILE as usize + 1],
        limit,
    )
    .expect_err("over phone browser limit");
    assert!(err.starts_with("huge.bin is too large"), "{err}");
    assert!(err.contains("100 MB"), "{err}");

    // Higher desktop limit accepts a payload larger than the phone cap.
    assert!(
        kept(
            "clip.bin",
            None,
            vec![0u8; files::LARGE_FILE as usize + 1],
            files::DESKTOP_DOWNLOAD_LIMIT,
        )
        .is_ok()
    );
    // Custom smaller limit enforces the caller's cap and names it in the error.
    let custom_err =
        kept("clip.bin", None, vec![0u8; 2_000_001], 2_000_000).expect_err("over caller limit");
    assert!(custom_err.contains("2.0 MB"), "{custom_err}");
}

/// Uploads a file with a path-bearing name and saves it with [`SaveTo::Download`],
/// checking that the worker returns its exact bytes under a cleaned name with its
/// content type and writes nothing to disk. Setup as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn uploaded_file_is_saved_into_bytes() {
    use matrix_sdk::attachment::AttachmentConfig;
    use matrix_sdk::config::SyncSettings;

    use crate::matrix::MatrixCmd;
    use crate::matrix::testing::spawn_that_asks_for_older;
    use crate::paths::Paths;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat save-bytes test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let mut request = matrix_sdk::ruma::api::client::room::create_room::v3::Request::new();
    request.name = Some(format!("Save bytes test {}", std::process::id()));
    let own_room = uploader.create_room(request).await.unwrap();
    let raw_name = format!("../secret/rat-save-{}.txt", std::process::id());
    let expected_name = format!("rat-save-{}.txt", std::process::id());
    let payload = format!("saved into bytes {}", std::process::id()).into_bytes();
    own_room
        .send_attachment(
            &raw_name,
            &mime::TEXT_PLAIN,
            payload.clone(),
            AttachmentConfig::new(),
        )
        .await
        .unwrap();
    let room_id = own_room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-save-bytes-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn_that_asks_for_older(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut opened = false;
        let mut requested = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if !opened => {
                    if rooms.iter().any(|room| room.id == room_id) {
                        opened = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.clone(),
                            generation: 1,
                        });
                    }
                }
                MatrixEvent::Timeline { messages, .. } if !requested => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.file.as_ref())
                        .find(|file| file.name.contains(&expected_name));
                    if let Some(file) = found {
                        // Prove the uncleaned path-bearing name reached the worker, so
                        // the assertion below tests worker-side cleaning rather than
                        // SDK/server stripping.
                        assert_eq!(file.name, raw_name);
                        requested = true;
                        handle.send(MatrixCmd::SaveFile {
                            file: file.clone(),
                            to: SaveTo::Download,
                            open: true,
                            max_bytes: Some(files::LARGE_FILE),
                        });
                    }
                }
                MatrixEvent::FileSaved { open, result, .. } => {
                    return (open, result.expect("file could not be saved into bytes"));
                }
                _ => {}
            }
        }
    };
    let (open, saved) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for Saved::Bytes");
    assert!(open);
    let Saved::Bytes { name, mime, data } = saved else {
        panic!("expected Saved::Bytes, got {saved:?}");
    };
    assert_eq!(name, expected_name);
    assert_eq!(mime, "text/plain");
    assert_eq!(data.to_vec(), payload);

    // Nothing named after the attachment was written under `root`.
    fn contains_name(dir: &std::path::Path, needle: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name().to_string_lossy().contains(needle) {
                return true;
            }
            if path.is_dir() && contains_name(&path, needle) {
                return true;
            }
        }
        false
    }
    assert!(
        !contains_name(&root, &expected_name),
        "SaveTo::Download wrote {expected_name} under {}",
        root.display()
    );

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = own_room.leave().await;
    let _ = std::fs::remove_dir_all(root);
}

/// Sends an encrypted picture (`m.image`, `MediaSource::Encrypted`) into an encrypted
/// room and verifies `MatrixCmd::SaveFile` decrypts and returns the exact original
/// bytes both for `SaveTo::Download` (`Saved::Bytes`) and `SaveTo::Dir` (`Saved::Path`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn encrypted_picture_is_saved_as_exact_original_bytes_and_file() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    use crate::matrix::MatrixCmd;
    use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
    use crate::matrix::manage::{ManageCmd, ManageEvent};
    use crate::model::ImageSource;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("enc-pic-dl", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();
    let dl_dir = std::env::temp_dir().join(format!("matrix-rat-enc-pic-dl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dl_dir);
    std::fs::create_dir_all(&dl_dir).unwrap();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat enc-pic {tag}"),
            topic: None,
            alias: None,
            encrypted: true,
        });
        let room_id = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Manage(ManageEvent::Opened { request: 1, result }) => {
                        break result.expect("create encrypted room failed");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out creating encrypted room");
        cleanup_rooms.push(room_id.clone());

        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        let mut png = Vec::new();
        crate::images::demo_picture(96, 64)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let file_name = format!("enc-original-{tag}.png");
        alice.handle.send(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 1,
            room_id: room_id.clone(),
            files: vec![
                crate::files::Source::Bytes {
                    name: file_name.clone(),
                    mime: "image/png".to_owned(),
                    data: png.clone().into(),
                    video: None,
                    small: None,
                }
                .into(),
            ],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        });

        let attachment = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    } if rid == room_id => {
                        if let Some(info) = messages.iter().find_map(|m| {
                            m.event_id()?;
                            m.image.as_ref().filter(|img| img.name == file_name)
                        }) {
                            assert!(
                                matches!(
                                    &info.source,
                                    ImageSource::Matrix(src)
                                        if matches!(src.full, MediaSource::Encrypted(_))
                                ),
                                "expected encrypted MediaSource, got {:?}",
                                info.source
                            );
                            let att = info.attachment().expect("encrypted image attachment");
                            assert!(matches!(*att.source, MediaSource::Encrypted(_)));
                            break att;
                        }
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for encrypted picture in timeline");

        // 1. SaveTo::Download -> Saved::Bytes with exact original bytes, name, safe image MIME.
        alice.handle.send(MatrixCmd::SaveFile {
            file: attachment.clone(),
            to: SaveTo::Download,
            open: false,
            max_bytes: Some(files::LARGE_FILE),
        });
        let downloaded = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::FileSaved { open, result, .. } => {
                        assert!(!open);
                        break result.expect("SaveTo::Download failed");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for SaveTo::Download");
        let Saved::Bytes { name, mime, data } = downloaded else {
            panic!("expected Saved::Bytes, got {downloaded:?}");
        };
        assert_eq!(name, file_name);
        assert_eq!(mime, "image/png");
        assert_eq!(data.to_vec(), png);

        // 2. SaveTo::Dir -> Saved::Path with exact original bytes on disk.
        alice.handle.send(MatrixCmd::SaveFile {
            file: attachment,
            to: SaveTo::Dir(dl_dir.clone()),
            open: false,
            max_bytes: None,
        });
        let written = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::FileSaved { open, result, .. } => {
                        assert!(!open);
                        break result.expect("SaveTo::Dir failed");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for SaveTo::Dir");
        let Saved::Path(path) = written else {
            panic!("expected Saved::Path, got {written:?}");
        };
        assert!(path.starts_with(&dl_dir), "{}", path.display());
        assert_eq!(std::fs::read(&path).unwrap(), png);
    })
    .catch_unwind()
    .await;

    let _ = std::fs::remove_dir_all(&dl_dir);
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// A4-6: A panic inside a `Media::save` task clears `Media::busy` (allowing immediate
/// retry) and still delivers `MatrixEvent::FileSaved { result: Err(_) }` so `App::saving`
/// never stays wedged.
#[tokio::test]
async fn panicked_media_save_clears_busy_and_sends_failure() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, tx);

    media.spawn_save_work("file-1".to_owned(), true, async {
        panic!("synthetic media save panic");
    });

    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for FileSaved failure")
        .expect("events closed");
    match event {
        MatrixEvent::FileSaved { key, open, result } => {
            assert_eq!(key, "file-1");
            assert!(open);
            assert!(result.is_err(), "panic must report FileSaved Err");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(
        lock_or_recover(&media.busy).is_empty(),
        "Media::busy must clear before FileSaved failure arrives"
    );
}

/// The app hears of a file that was saved without content, into a folder or for the browser's
/// downloads, unless its sender says that it has some: then the save failed.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_saved_without_content_is_told_apart_and_one_that_has_some_failed() {
    let server = Files::default();
    server.put("download/note", b"");
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(server.serve().await, tx);
    let dir = crate::upload::tests::Scratch::new("saved-empty");
    for (size, whole) in [(Some(5), false), (Some(0), true), (None, true)] {
        for to in [SaveTo::Dir(dir.0.clone()), SaveTo::Download] {
            let file = Attachment {
                key: "note".to_owned(),
                name: "note.txt".to_owned(),
                kind: crate::model::MediaKind::File,
                source: Box::new(MediaSource::Plain("mxc://example.org/note".into())),
                size,
                mime: None,
                audio: None,
                gif_loop: false,
            };
            media.save(file, to.clone(), false, None);
            let answer = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
            let Some(MatrixEvent::FileSaved { result, .. }) = answer.unwrap() else {
                panic!("not the answer to a save");
            };
            match result {
                Err(why) => assert_eq!((whole, why.as_str()), (false, "the download failed")),
                Ok(Saved::Empty(path)) => {
                    assert!(whole && to != SaveTo::Download, "{size:?}");
                    assert_eq!(std::fs::read(path).unwrap(), b"");
                }
                Ok(Saved::Bytes { data, .. }) => {
                    assert!(whole && to == SaveTo::Download, "{size:?}");
                    assert_eq!(data.size(), 0);
                }
                Ok(Saved::Path(_)) => panic!("not said to be empty ({size:?})"),
            }
        }
    }
}
