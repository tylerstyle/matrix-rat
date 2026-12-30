use std::io::{Cursor, Read};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use matrix_sdk::Client;
use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::{OwnedMxcUri, UInt};
use matrix_sdk_base::crypto::AttachmentDecryptor;

use super::control::{Control, Step};
use super::notes::{Interrupted, Noted, take_interrupted};
use super::slices::{Io, SLICE, UploadError};
use super::{BigUploadCmd, BigUploadState, BigUploadUpdate, BigUploads, QUEUEING_WAIT, Running};
use crate::files::PickedFile;
use crate::format::Outgoing;
use crate::matrix::MatrixEvent;
use crate::matrix::lanes::{Lanes, Rest};
use crate::matrix::outbox::Outbox;
use crate::movie::tests::{bx, iphone_mov};
use crate::picture_metadata::Metadata;

/// A big file's bytes in memory, read and gathered as the browser does it, with
/// what it was asked.
#[derive(Default)]
pub(super) struct FakeIo {
    pub(super) file: Vec<u8>,
    pub(super) out: Vec<u8>,
    /// The slices read: where and how long.
    pub(super) reads: Vec<(u64, usize)>,
    /// The parts kept: their lengths (`None` for the rest of the file).
    pub(super) parts: Vec<Option<usize>>,
    /// Answers to give to uploads, in turn.
    pub(super) answers: Vec<Result<OwnedMxcUri, UploadError>>,
    /// The uploads asked for: their type and length.
    pub(super) uploads: Vec<(String, usize)>,
    /// The session's token at each upload.
    pub(super) tokens: Vec<Option<String>>,
}

impl FakeIo {
    pub(super) fn of(file: &[u8]) -> Self {
        Self {
            file: file.to_vec(),
            ..Self::default()
        }
    }
}

impl Io for FakeIo {
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String> {
        self.reads.push((at, len));
        let at = at as usize;
        let bytes = self.file.get(at..at + len).ok_or("past its end")?;
        into.clear();
        into.extend_from_slice(bytes);
        Ok(())
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.parts.push(Some(bytes.len()));
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn keep_rest(&mut self, at: u64) -> Result<(), String> {
        self.parts.push(None);
        let rest = self.file[at as usize..].to_vec();
        self.out.extend_from_slice(&rest);
        Ok(())
    }

    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError> {
        self.uploads.push((content_type.to_owned(), self.out.len()));
        self.tokens.push(client.access_token());
        let total = self.out.len() as u64;
        progress(total / 2, total);
        progress(total, total);
        self.answers.remove(0)
    }
}

/// Bytes that are no particular file.
pub(super) fn noise(len: usize) -> Vec<u8> {
    (0..len).map(|n| (n * 7919 % 251) as u8).collect()
}

pub(super) fn picked(name: &str, mime: &str, bytes: &[u8]) -> PickedFile {
    PickedFile::from_bytes(name, mime, bytes.to_vec())
}

pub(super) fn copy(keys: &MediaEncryptionInfo) -> MediaEncryptionInfo {
    MediaEncryptionInfo {
        encryption_info: keys.encryption_info.clone(),
        hashes: keys.hashes.clone(),
    }
}

/// Decrypts what went out with what the message says of it, as anyone's app does:
/// the SDK's decryptor, which checks the hash over all of it at the end.
pub(super) fn decrypted(out: &[u8], keys: MediaEncryptionInfo) -> Vec<u8> {
    let mut input = Cursor::new(out);
    let mut reader = AttachmentDecryptor::new(&mut input, keys).unwrap();
    let mut plain = Vec::new();
    reader.read_to_end(&mut plain).unwrap();
    plain
}

/// An iPhone's QuickTime video with `media` bytes of video data: `ftyp`, `wide`,
/// `mdat`, then `moov` at the end, as the camera writes it.
pub(super) fn big_mov(media: usize) -> Vec<u8> {
    let small = iphone_mov(b"hvc1", true);
    // `ftyp` (20 bytes), `wide` (8), `mdat` (72), then `moov`.
    let mut file = small[..28].to_vec();
    file.extend_from_slice(&bx(b"mdat", &noise(media)));
    file.extend_from_slice(&small[100..]);
    assert_eq!(&small[104..108], b"moov");
    file
}

/// The worker answers every cancel once: an upload on its way is stopped (its task
/// ends) and nothing was sent; one whose message was queued before the cancel came
/// was sent, and is not stopped; one not known (never started, or failed and
/// forgotten) sent nothing; one being queued is left to its task to answer.
#[tokio::test]
async fn the_worker_answers_a_cancel_with_whether_the_file_was_sent() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client, events);
    /// Set when the task holding it ends (an abort drops it).
    struct Ends(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Ends {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    // An upload at `step`, whose task waits for ever: whether it ended.
    fn add(
        uploads: &mut BigUploads,
        upload: u64,
        step: Step,
    ) -> Arc<std::sync::atomic::AtomicBool> {
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ends = Ends(Arc::clone(&ended));
        let task = uploads.tasks.spawn(async move {
            let _ends = ends;
            std::future::pending::<()>().await;
        });
        let control = Arc::new(Control::default());
        if let Ok(mut now) = control.0.lock() {
            *now = step;
        }
        uploads.running.insert(
            upload,
            Running {
                attempt: 2,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        ended
    }
    let mut answer = || match answers.try_recv() {
        Ok(MatrixEvent::BigUpload(update)) => Some((update.upload, update.state)),
        _ => None,
    };
    let (events, _) = crate::matrix::matrix_event_channel();
    let lanes = Lanes::new(events, Outbox::nobody(), Default::default());
    let on_its_way = add(&mut uploads, 1, Step::Uploading);
    let queued = add(&mut uploads, 2, Step::Queued);
    add(&mut uploads, 3, Step::Queueing { cancel: false });

    uploads.cancel(1, &lanes).await;
    assert_eq!(
        answer(),
        Some((1, BigUploadState::Cancelled { sent: false }))
    );
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(
        on_its_way.load(std::sync::atomic::Ordering::SeqCst),
        "the upload went on"
    );
    assert!(!uploads.running.contains_key(&1));

    uploads.cancel(2, &lanes).await;
    assert_eq!(
        answer(),
        Some((2, BigUploadState::Cancelled { sent: true }))
    );
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!queued.load(std::sync::atomic::Ordering::SeqCst));

    uploads.cancel(9, &lanes).await;
    assert_eq!(
        answer(),
        Some((9, BigUploadState::Cancelled { sent: false }))
    );

    uploads.cancel(3, &lanes).await;
    assert_eq!(answer(), None, "its task answers");
    assert_eq!(
        uploads.running[&3].control.step(),
        Step::Queueing { cancel: true }
    );
    uploads.stop().await;
}

/// At the end of the session, an upload whose message is in the send queue already
/// is no longer noted as under way, also where its task had not removed the note yet
/// (it is stopped there): the send queue sends it, and the next start must not tell
/// it as not sent. One still uploading stays noted. Before, a task stopped between
/// the two left the note, and the file was told as not sent (attached again, it went
/// twice).
#[tokio::test]
async fn an_upload_in_the_send_queue_is_not_told_as_cut_off_after_the_session_ends() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    for (upload, step) in [(1, Step::Queued), (2, Step::Uploading)] {
        let task = uploads.tasks.spawn(std::future::pending::<()>());
        let control = Arc::new(Control::default());
        if let Ok(mut now) = control.0.lock() {
            *now = step;
        }
        uploads.running.insert(
            upload,
            Running {
                attempt: 1,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        uploads
            .under_way
            .note(Noted {
                upload,
                room_id: "!room:localhost".into(),
                name: format!("{upload}.mp4"),
                size: 1,
                waiting: false,
                handed: false,
            })
            .await;
    }
    uploads.stop().await;
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, ["2.mp4"]);
}

/// At the end of the session, an upload whose message is being handed to the send
/// queue is given a moment to learn whether it is in it: one that is no longer
/// noted as under way. One that takes longer than the wait is stopped and stays
/// noted, and the end of the session waits no longer than that. Before, one being
/// handed over was stopped at once and stayed noted: told as not sent at the next
/// start, though the send queue sent it (attached again, it went twice).
#[tokio::test(start_paused = true)]
async fn an_upload_being_handed_to_the_send_queue_is_waited_for_at_the_end_of_the_session() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let mut controls = Vec::new();
    for upload in [1, 2] {
        let task = uploads.tasks.spawn(std::future::pending::<()>());
        let control = Arc::new(Control::default());
        assert!(control.begin_queueing());
        controls.push(Arc::clone(&control));
        uploads.running.insert(
            upload,
            Running {
                attempt: 1,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        uploads
            .under_way
            .note(Noted {
                upload,
                room_id: "!room:localhost".into(),
                name: format!("{upload}.mp4"),
                size: 1,
                waiting: false,
                handed: false,
            })
            .await;
    }
    // The first is in the send queue a moment later; the second never learns.
    let first = Arc::clone(&controls[0]);
    let _queued = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(first.end(Ok(())), Some(BigUploadState::Sent));
    });
    let begun = tokio::time::Instant::now();
    uploads.stop().await;
    assert!(begun.elapsed() < QUEUEING_WAIT + std::time::Duration::from_millis(100));
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, ["2.mp4"]);
}

/// What is said of a big upload in the log or a `Debug` print holds nothing of the
/// user's: no room, no name, no caption, no reason (which may be the server's).
#[test]
fn big_uploads_print_nothing_private() {
    let start = BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 3,
        attempt: 2,
        room_id: "!secret-room:example.org".into(),
        file: picked("secret-holiday.mov", "video/secret", &[1, 2, 3]),
        caption: Some(Outgoing::Text {
            plain: "secret caption".into(),
            html: None,
            mentions: None,
        }),
        reply_to: Some("$secret-event".into()),
    };
    assert_eq!(
        format!("{start:?}"),
        "Start(upload 3, attempt 2, 3 bytes, caption: true, reply: true)"
    );
    let failed = BigUploadUpdate {
        upload: 3,
        attempt: 2,
        state: BigUploadState::Failed("the server said: secret words".into()),
    };
    let shown = format!("{failed:?}");
    assert!(!shown.contains("secret"), "{shown}");
    assert_eq!(
        format!("{:?}", BigUploadState::Uploading { sent: 5, total: 10 }),
        "Uploading(5/10)"
    );
    let cut = Interrupted {
        room_id: "!secret-room:example.org".into(),
        name: "secret-holiday.mov".into(),
        size: 3,
        waiting: false,
        maybe_sent: false,
    };
    assert_eq!(format!("{cut:?}"), "Interrupted(3 bytes)");
}

/// A big file sent through the worker into an encrypted room arrives as the SDK's
/// own would: one message with an `EncryptedFile` that another session of ours
/// (made before the send, so the room's key reaches it) downloads and decrypts back
/// to the same bytes, the hash over all slices checked. Natively the bytes are in
/// memory and the SDK uploads them ([`super::slices::MemoryIo`]); the slices, the keys and the
/// message are those of the browser's way.
///
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass cargo test
/// big_upload -- --ignored` against `scripts/dev-homeserver.sh`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_big_file_sent_in_slices_is_decrypted_by_another_session() {
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::room::MessagesOptions;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::{
        AnySyncMessageLikeEvent, AnySyncTimelineEvent, InitialStateEvent, SyncMessageLikeEvent,
    };

    use super::super::{MatrixCmd, spawn};
    use crate::paths::Paths;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let run = std::process::id();

    // The other session first: its keys are on the server before the file is sent.
    let other = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    other
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("big upload reader")
        .send()
        .await
        .unwrap();
    other.sync_once(SyncSettings::default()).await.unwrap();
    let mut create = CreateRoom::new();
    create.name = Some(format!("big upload {run}"));
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_id = other
        .create_room(create)
        .await
        .unwrap()
        .room_id()
        .to_owned();

    let root = std::env::temp_dir().join(format!("matrix-rat-big-upload-{run}"));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let name = format!("big-{run}.bin");
    let bytes = noise(2 * SLICE + 54_321);
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let sending = async {
        let mut started = false;
        let mut seen = Vec::new();
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms)
                    if !started && rooms.iter().any(|room| room.id == room_id.as_str()) =>
                {
                    started = true;
                    handle.send(MatrixCmd::OpenRoom {
                        room_id: room_id.to_string(),
                        generation: 1,
                    });
                    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Start {
                        metadata: Metadata::Keep,
                        upload: 1,
                        attempt: 1,
                        room_id: room_id.to_string(),
                        file: picked(&name, "", &bytes),
                        caption: None,
                        reply_to: None,
                    }));
                }
                MatrixEvent::BigUpload(BigUploadUpdate { state, .. }) => match state {
                    BigUploadState::Sent => return seen,
                    BigUploadState::Failed(why) => panic!("not sent: {why}"),
                    going => seen.push(going),
                },
                _ => {}
            }
        }
    };
    let seen = tokio::time::timeout(Duration::from_secs(90), sending)
        .await
        .expect("timed out sending the big file");
    assert_eq!(seen.first(), Some(&BigUploadState::Encrypting));
    assert!(
        seen.iter()
            .any(|state| matches!(state, BigUploadState::Uploading { .. })),
        "{seen:?}"
    );

    // The other session reads it.
    let reading = async {
        loop {
            other.sync_once(SyncSettings::default()).await.unwrap();
            let room = other.get_room(&room_id).expect("the room");
            let found = room.messages(MessagesOptions::backward()).await.unwrap();
            for event in found.chunk {
                let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                    SyncMessageLikeEvent::Original(message),
                ))) = event.raw().deserialize()
                else {
                    continue;
                };
                let MessageType::File(file) = message.content.msgtype else {
                    continue;
                };
                if file.body != name {
                    continue;
                }
                return file;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let file = tokio::time::timeout(Duration::from_secs(60), reading)
        .await
        .expect("the other session never read the message");
    assert!(matches!(file.source, MediaSource::Encrypted(_)));
    assert_eq!(
        file.info.as_ref().and_then(|info| info.size),
        UInt::new(bytes.len() as u64)
    );
    let request = MediaRequestParameters {
        source: file.source.clone(),
        format: MediaFormat::File,
    };
    let fetched = other
        .media()
        .get_media_content(&request, false)
        .await
        .unwrap();
    assert!(fetched == bytes, "the file came back different");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    if let Some(room) = other.get_room(&room_id) {
        let _ = room.leave().await;
    }
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
