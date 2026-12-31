use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::attachment::AttachmentConfig;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::MxcUri;
use matrix_sdk::ruma::events::room::MediaSource;

use super::load_audio;
use crate::audio::{self, Fetched};
use crate::matrix::media::Media;
use crate::matrix::media::tests::{Files, serve_with};
use crate::matrix::testing::spawn_that_asks_for_older;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::Attachment;
use crate::paths::Paths;

#[tokio::test(flavor = "multi_thread")]
async fn a_sound_is_fetched_into_a_private_file_one_at_a_time() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;
    use std::os::unix::fs::PermissionsExt;

    let plain: Vec<u8> = (0..3000u32).map(|n| (n % 7) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let client = serve_with(Arc::default(), secret).await;
    let attachment = |name: &str, size: Option<u64>| {
        let source = if name.ends_with("secret") {
            let uri = <&MxcUri>::from(name).to_owned();
            let file = EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
            MediaSource::Encrypted(Box::new(file))
        } else {
            MediaSource::Plain(<&MxcUri>::from(name).to_owned())
        };
        Attachment {
            key: name.to_owned(),
            name: "../../.bashrc".to_owned(),
            size,
            kind: crate::model::MediaKind::Voice,
            source: Box::new(source),
            audio: Some(Arc::new(crate::model::AudioMeta {
                mime: Some("audio/ogg".to_owned()),
                ..Default::default()
            })),
            mime: None,
            gif_loop: false,
        }
    };
    let root = std::env::temp_dir().join(format!("matrix-rat-sound-{}", std::process::id()));
    let dir = root.join("default-audio");

    // Decrypted, in a file of its own: owner-only, named at random, never after
    // the sender's name, and gone when dropped.
    let sound = load_audio(
        &client,
        &attachment("mxc://example.org/secret", None),
        dir.clone(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(sound.path()).unwrap(), plain);
    let mode = std::fs::metadata(sound.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(sound.path().parent(), Some(dir.as_path()));
    let name = sound
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        name.starts_with("play-") && name.ends_with(".ogg"),
        "{name}"
    );
    let path = sound.path().to_owned();
    drop(sound);
    assert!(!path.exists());
    // Too large, by the sender's word (nothing is asked) or by what arrives.
    let large = attachment("mxc://example.org/declared", Some(audio::MAX_FILE + 1));
    let refused = load_audio(&client, &large, dir.clone()).await.unwrap_err();
    assert!(refused.starts_with("too large to play here"), "{refused}");
    let missing = attachment("mxc://example.org/x", None);
    let failed = load_audio(&client, &missing, dir.clone())
        .await
        .unwrap_err();
    assert_eq!(failed, "the download failed");

    // Through the worker's way in: one at a time. A download that is replaced, or
    // given up, is not answered.
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client.clone(), events);
    media.fetch_audio(
        1,
        attachment("mxc://example.org/endless", None),
        Some(dir.clone()),
    );
    media.fetch_audio(
        2,
        attachment("mxc://example.org/secret", None),
        Some(dir.clone()),
    );
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::AudioFetched {
            id: 2,
            result: Ok(sound @ Fetched::File(_)),
        } => drop(sound),
        other => panic!("{}", other.describe()),
    }
    // Without a folder (the browser's), the decrypted bytes are the answer, and
    // nothing is written.
    media.fetch_audio(7, attachment("mxc://example.org/secret", None), None);
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::AudioFetched {
            id: 7,
            result: Ok(Fetched::Bytes(bytes)),
        } => assert_eq!(bytes, plain),
        other => panic!("{}", other.describe()),
    }
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing is written for the browser"
    );
    media.fetch_audio(
        8,
        attachment("mxc://example.org/declared", Some(audio::MAX_FILE + 1)),
        None,
    );
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::AudioFetched {
            id: 8,
            result: Err(refused),
        } => assert!(refused.starts_with("too large to play here"), "{refused}"),
        other => panic!("{}", other.describe()),
    }
    media.fetch_audio(
        3,
        attachment("mxc://example.org/endless", None),
        Some(dir.clone()),
    );
    media.cancel_audio();
    let late = tokio::time::timeout(Duration::from_millis(500), answers.recv()).await;
    assert!(late.is_err(), "a download given up is not answered");
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing is left"
    );

    // A sound to transcribe is fetched beside the one to play and beside others
    // of its kind; one is given up by its number, and then not answered.
    media.fetch_audio(
        4,
        attachment("mxc://example.org/endless", None),
        Some(dir.clone()),
    );
    media.fetch_speech(
        5,
        attachment("mxc://example.org/endless", None),
        dir.clone(),
    );
    media.fetch_speech(6, attachment("mxc://example.org/secret", None), dir.clone());
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::SpeechFetched {
            id: 6,
            result: Ok(sound),
        } => {
            assert_eq!(std::fs::read(sound.path()).unwrap(), plain);
            assert_eq!(sound.path().parent(), Some(dir.as_path()));
        }
        other => panic!("{}", other.describe()),
    }
    media.cancel_speech(5);
    media.cancel_speech(99);
    media.cancel_audio();
    let late = tokio::time::timeout(Duration::from_millis(500), answers.recv()).await;
    assert!(late.is_err(), "a download given up is not answered");
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing is left"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Sends an audio file into an unencrypted room of the test user, then checks that
/// the worker presents it as audio with its type kept, and fetches it into a private
/// file of its own to be played, and (for the browser) as its bytes. Setup as for the
/// other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn uploaded_audio_is_fetched_into_a_private_file() {
    use std::os::unix::fs::PermissionsExt;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let sender = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    sender
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat audio test")
        .send()
        .await
        .unwrap();
    sender.sync_once(SyncSettings::default()).await.unwrap();
    let room = sender
        .joined_rooms()
        .into_iter()
        .find(|room| !room.encryption_state().is_encrypted())
        .expect("the test user has joined an unencrypted room");
    // Not a real sound: nothing plays it here, only its bytes are compared.
    let name = format!("../rat-{}.ogg", std::process::id());
    let sound: Vec<u8> = b"OggS"
        .iter()
        .copied()
        .chain((0..20_000u32).map(|n| (n % 251) as u8))
        .collect();
    let ogg: mime::Mime = "audio/ogg".parse().unwrap();
    room.send_attachment(&name, &ogg, sound.clone(), AttachmentConfig::new())
        .await
        .unwrap();
    let room_id = room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-audio-{}", std::process::id()));
    let dir = root.join("run").join("it-audio");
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
        let mut browser_ask = None;
        let mut fetched_file = None;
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
                        .find(|file| {
                            file.name.ends_with(&name[3..])
                                && file.kind == crate::model::MediaKind::Audio
                        });
                    if let Some(file) = found {
                        requested = true;
                        let meta = file.audio.as_ref().expect("audio is described");
                        assert_eq!(meta.mime.as_deref(), Some("audio/ogg"));
                        // The first is given up for the second (unless it was done
                        // before the second was asked for); the second is answered.
                        for id in [1, 2] {
                            handle.send(MatrixCmd::FetchAudio {
                                id,
                                file: file.clone(),
                                dir: Some(dir.clone()),
                            });
                        }
                        // The browser's way: the bytes, after the file.
                        browser_ask = Some(file.clone());
                    }
                }
                MatrixEvent::AudioFetched {
                    id: 2,
                    result: Ok(Fetched::File(file)),
                } => {
                    fetched_file = Some(file);
                    if let Some(file) = browser_ask.take() {
                        handle.send(MatrixCmd::FetchAudio {
                            id: 3,
                            file,
                            dir: None,
                        });
                    }
                }
                MatrixEvent::AudioFetched {
                    id: 3,
                    result: Ok(Fetched::Bytes(bytes)),
                } => {
                    let file = fetched_file.take().expect("the file came first");
                    return (file, bytes);
                }
                MatrixEvent::AudioFetched { id: 2 | 3, result } => {
                    panic!("the sound could not be fetched: {result:?}");
                }
                _ => {}
            }
        }
    };
    let (fetched, bytes) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the sound");
    assert_eq!(bytes, sound);
    assert_eq!(std::fs::read(fetched.path()).unwrap(), sound);
    let mode = std::fs::metadata(fetched.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(fetched.path().parent(), Some(dir.as_path()));
    let file_name = fetched
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        file_name.starts_with("play-") && file_name.ends_with(".ogg"),
        "{file_name}"
    );
    let path = fetched.path().to_owned();
    drop(fetched);
    assert!(!path.exists());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// A sound or a video that comes without a byte: the download failed if its sender says that it has
/// content, and else its file is empty, which is said instead of playing nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_sound_or_a_video_that_comes_empty_says_so_or_that_it_failed() {
    use crate::video::FetchError;

    let files = Files::default();
    files.put("download/clip", b"");
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(files.serve().await, events);
    let mut next = async || {
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv()).await;
        answer.unwrap().unwrap()
    };
    let dir = crate::upload::tests::Scratch::new("empty-sound");
    for (size, sound, video) in [
        (Some(5), "the download failed", FetchError::Failed),
        (Some(0), "the file is empty", FetchError::Empty),
        (None, "the file is empty", FetchError::Empty),
    ] {
        let file = Attachment {
            key: "clip".to_owned(),
            name: "clip".to_owned(),
            size,
            kind: crate::model::MediaKind::Audio,
            source: Box::new(MediaSource::Plain("mxc://example.org/clip".into())),
            audio: None,
            mime: None,
            gif_loop: false,
        };
        // The terminal has a folder for it, the browser has none.
        for to in [Some(dir.0.clone()), None] {
            media.fetch_audio(1, file.clone(), to);
            let MatrixEvent::AudioFetched { result, .. } = next().await else {
                panic!("not the answer for a sound");
            };
            assert_eq!(result.err().as_deref(), Some(sound), "{size:?}");
        }
        media.fetch_speech(2, file.clone(), dir.0.clone());
        let MatrixEvent::SpeechFetched { result, .. } = next().await else {
            panic!("not the answer for a sound to write down");
        };
        assert_eq!(result.err().as_deref(), Some(sound), "{size:?}");
        media.fetch_video(3, file, 1000);
        let MatrixEvent::VideoFetched { result, .. } = next().await else {
            panic!("not the answer for a video");
        };
        assert_eq!(result.err(), Some(video), "{size:?}");
    }
}
