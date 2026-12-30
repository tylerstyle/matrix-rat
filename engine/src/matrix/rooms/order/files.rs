//! The same for files, which take a while to be read and made ready.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use super::*;
use crate::files::PickedFile;
use crate::matrix::direct::Door;
use crate::matrix::outbox::ByHand;
use crate::matrix::rooms::stopped::{Held, with_a_slow_store};
use crate::matrix::{BigUploadCmd, BigUploadState, OutgoingFile};
use crate::picture_metadata::Metadata;
use crate::upload::tests::{Scratch, bytes, png};

/// How long a file may take in these tests, wherever it stands still.
const LONG: Duration = Duration::from_millis(400);

fn sends(send: u64, room: &str, file: OutgoingFile, reply_to: Option<&str>) -> MatrixCmd {
    MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send,
        room_id: room.to_owned(),
        files: vec![file],
        caption: Some(text("a caption")),
        reply_to: reply_to.map(ToOwned::to_owned),
        noted: Vec::new(),
    }
}

fn notes() -> OutgoingFile {
    bytes("notes.txt", "text/plain", b"notes").into()
}

/// A text in another room.
fn elsewhere(send: u64) -> MatrixCmd {
    MatrixCmd::Send {
        send,
        room_id: THERE.to_owned(),
        message: text("in another room"),
        reply_to: None,
    }
}

/// A picture has to be read, looked at and made small first; a small file only to be read.
#[tokio::test(flavor = "multi_thread")]
async fn files_go_out_before_the_text_written_after_them() {
    let picture = png(1200, 900);
    let files: [(&str, &str, &[u8]); 2] = [
        ("picture.png", "image/png", &picture),
        ("notes.txt", "text/plain", b"notes"),
    ];
    let mut all = Vec::new();
    for (name, mime, data) in files {
        let mut stage = Stage::open().await;
        let mut overtaken = 0;
        for _ in 0..ROUNDS {
            let file = bytes(name, mime, data).into();
            overtaken += usize::from(stage.overtaken(sends(0, ROOM, file, None)).await);
        }
        all.push((name, overtaken));
    }
    let said = format!("overtaken, out of {ROUNDS}: {all:?}");
    assert!(all.iter().all(|(_, overtaken)| *overtaken == 0), "{said}");
}

/// Everybody has to see where a file belongs, also who cannot read it (the server), and whoever is
/// answered hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_answers_a_message_is_sent_as_an_answer_to_it() {
    let to_bob = json!({ "event_id": BOBS });
    let there_too = json!({ "event_id": BOBS_THERE });
    let last = json!({ "event_id": OLD });
    let answer = json!({ "m.in_reply_to": to_bob });
    let there = json!({ "rel_type": "m.thread", "event_id": OLD, "m.in_reply_to": there_too });
    let alone = json!({
        "rel_type": "m.thread", "event_id": OLD, "is_falling_back": true, "m.in_reply_to": last,
    });
    for room in [ROOM, CLOSED] {
        for (thread, reply_to, relation) in [
            (false, None, &Value::Null),
            (false, Some(BOBS), &answer),
            (true, None, &alone),
            (true, Some(BOBS_THERE), &there),
        ] {
            let mut stage = Stage::open().await;
            let command = sends(1, room, notes(), reply_to);
            let command = if thread { in_thread(command) } else { command };
            stage.timelines.handle_in_session(command).await;
            stage.timelines.settle_builds().await;
            assert_eq!(stage.answers(1).await, [(1, None)]);
            let taken = stage.took(1).await;
            assert_eq!(&taken[0]["m.relates_to"], relation, "{room}");
            if room == CLOSED {
                assert_eq!(taken[0]["algorithm"], "m.megolm.v1.aes-sha2");
                continue;
            }
            assert_eq!(taken[0]["body"], "a caption");
            assert_eq!(taken[0]["filename"], "notes.txt");
            let named = &taken[0]["m.mentions"]["user_ids"];
            let bob = reply_to.map_or(Value::Null, |_| json!([BOB]));
            assert_eq!(named, &bob, "{relation}");
        }
    }
}

/// The app is closed before the file went out: the next session, which has nothing but what the
/// send queue kept, still sends it where it belongs.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_goes_out_after_the_next_start_is_still_an_answer() {
    let scratch = Scratch::new("answers-later");
    let stores = scratch.0.join("stores");
    let mut stage =
        Stage::with(async |server| fake::client_with_databases(server, &stores).await).await;
    stage.sends(false).await;
    let commands = [
        sends(1, ROOM, notes(), Some(BOBS)),
        in_thread(sends(2, ROOM, notes(), Some(BOBS_THERE))),
    ];
    for command in commands {
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    assert_eq!(stage.answers(2).await, [(1, None), (2, None)]);
    stage.timelines.stop().await;
    assert!(stage.taken.lock().unwrap().is_empty());

    let Stage { server, taken, .. } = stage;
    let client = fake::client_with_databases(&server, &stores).await;
    client.send_queue().set_enabled(true).await;
    let all = async {
        while taken.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let all = tokio::time::timeout(Duration::from_secs(20), all).await;
    all.expect("the next session sends them");
    let taken: Vec<Value> = taken
        .lock()
        .unwrap()
        .iter()
        .map(|body| serde_json::from_str(body).unwrap())
        .collect();
    let to_bob = json!({ "event_id": BOBS });
    let there_too = json!({ "event_id": BOBS_THERE });
    let relations = [
        json!({ "m.in_reply_to": to_bob }),
        json!({ "rel_type": "m.thread", "event_id": OLD, "m.in_reply_to": there_too }),
    ];
    for (sent, relation) in taken.iter().zip(&relations) {
        assert_eq!(sent["filename"], "notes.txt");
        assert_eq!(&sent["m.relates_to"], relation);
        assert_eq!(sent["m.mentions"]["user_ids"], json!([BOB]));
    }
}

/// Files wait to be sent, say with no network, and more are sent: the stores of the app keep them
/// all. (Those in memory that the SDK has for tests keep the twenty newest. A file that is lost
/// there is refused, and holds up all that come after it.)
#[tokio::test(flavor = "multi_thread")]
async fn however_many_files_wait_to_be_sent_all_of_them_go_and_in_order() {
    let scratch = Scratch::new("many-wait");
    let stores = scratch.0.join("stores");
    let mut stage =
        Stage::with(async |server| fake::client_with_databases(server, &stores).await).await;
    stage.sends(false).await;
    let names: Vec<String> = (0..60).map(|n| format!("notes-{n}.txt")).collect();
    for (send, name) in (0..).zip(&names) {
        let file = bytes(name, "text/plain", b"notes").into();
        let command = sends(send, ROOM, file, None);
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    let answers = stage.answers(names.len()).await;
    assert!(answers.iter().all(|(_, refused)| refused.is_none()));
    stage.sends(true).await;
    let taken = stage.took(names.len()).await;
    let taken: Vec<&str> = taken
        .iter()
        .map(|sent| sent["filename"].as_str().unwrap())
        .collect();
    assert_eq!(taken, names);
}

/// The server never sends the message that is answered: the file is given back with its caption,
/// and not sent without what it answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_answers_a_message_that_does_not_come_is_given_back_in_time() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        original: LONG,
        ..Limits::default()
    });
    let command = sends(1, ROOM, notes(), Some(NEVER));
    stage.timelines.handle_in_session(command).await;
    stage.timelines.handle_in_session(says(THEN)).await;
    let why = "Could not send notes.txt: the message you answer could not be loaded in time";
    assert_eq!(
        stage.answers(2).await,
        [(1, Some(why.to_owned())), (0, None)]
    );
    let taken = stage.took(1).await;
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0]["body"], THEN);
}

/// A file that stands still while it is read (on a share whose other end is gone) holds up its
/// room for a while only, and no other room; what waits to be sent there can be put away
/// meanwhile. Nothing of it goes out later, when the read ends after all.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_stands_still_is_given_back_and_the_next_goes_on() {
    let mut stage = Stage::open().await;
    stage.sends(false).await;
    stage.timelines.handle_in_session(says("put away")).await;
    let item = stage.waits(None).await;
    assert_eq!(stage.answers(1).await, [(0, None)]);
    stage.timelines.lanes.set_limits(Limits {
        reading: LONG,
        ..Limits::default()
    });
    let (goes_on, stands) = mpsc::channel::<()>();
    let stands = Mutex::new(stands);
    let ended = Arc::new(AtomicBool::new(false));
    stage.timelines.uploads.prepare_with(Arc::new({
        let ended = ended.clone();
        move |file, metadata, limit, progress| {
            if let Some(progress) = &progress {
                progress.opened();
                progress.bytes(64 * 1024);
                let _ = stands.lock().unwrap().recv();
            }
            let made = crate::matrix::upload::prepare(file, metadata, limit, None);
            ended.store(true, Ordering::SeqCst);
            made
        }
    }));
    let scratch = Scratch::new("stands-still");
    let file = scratch.file("notes.txt", b"notes");
    let commands = [
        sends(1, ROOM, file.into(), None),
        says(THEN),
        elsewhere(3),
        deletes(item),
    ];
    for command in commands {
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    let why = "notes.txt: reading it is too slow";
    let heard = [(3, None), (1, Some(why.to_owned())), (0, None)];
    assert_eq!(stage.answers(3).await, heard);
    goes_on.send(()).unwrap();
    while !ended.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    stage.timelines.lanes.empty().await;
    stage.sends(true).await;
    stage.took(2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut taken: Vec<String> = stage
        .took(2)
        .await
        .iter()
        .map(|sent| sent["body"].as_str().unwrap().to_owned())
        .collect();
    taken.sort();
    assert_eq!(taken, [THEN, "in another room"]);
}

/// One that is slow, but goes on, takes as long as it takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_read_slowly_is_waited_for() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        reading: LONG,
        ..Limits::default()
    });
    stage
        .timelines
        .uploads
        .prepare_with(Arc::new(|file, metadata, limit, progress| {
            if let Some(progress) = &progress {
                progress.opened();
                for _ in 0..8 {
                    std::thread::sleep(LONG / 4);
                    progress.bytes(4 * 1024);
                }
            }
            crate::matrix::upload::prepare(file, metadata, limit, None)
        }));
    let scratch = Scratch::new("read-slowly");
    let file = scratch.file("notes.txt", b"notes");
    assert!(!stage.overtaken(sends(1, ROOM, file.into(), None)).await);
    assert_eq!(stage.answers(2).await, [(1, None), (0, None)]);
}

/// Bytes in memory need not be read, and the work on them has its limit, too.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_takes_too_long_to_be_made_ready_is_given_back() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        decoding: LONG,
        ..Limits::default()
    });
    stage
        .timelines
        .uploads
        .prepare_with(Arc::new(|file, metadata, limit, progress| {
            std::thread::sleep(LONG * 2);
            crate::matrix::upload::prepare(file, metadata, limit, progress)
        }));
    let command = sends(1, ROOM, notes(), None);
    stage.timelines.handle_in_session(command).await;
    stage.timelines.handle_in_session(says(THEN)).await;
    let why = "notes.txt took too long to process".to_owned();
    assert_eq!(stage.answers(2).await, [(1, Some(why)), (0, None)]);
    tokio::time::sleep(LONG * 2).await;
    assert_eq!(stage.took(1).await.len(), 1);
}

/// Before the first of several files goes, the metadata of each picture is looked at. What takes
/// too long then is not begun once more: nothing is sent, and all come back.
#[test]
fn files_whose_metadata_takes_too_long_to_look_at_are_given_back_at_once() {
    with_a_slow_store(async {
        let mut stage = Stage::open().await;
        stage.timelines.lanes.set_limits(Limits {
            decoding: Duration::from_millis(50),
            ..Limits::default()
        });
        let readied = Arc::new(AtomicBool::new(false));
        let was = readied.clone();
        let prepare = move |file, metadata, limit, progress| {
            was.store(true, Ordering::SeqCst);
            crate::matrix::upload::prepare(file, metadata, limit, progress)
        };
        stage.timelines.uploads.prepare_with(Arc::new(prepare));
        let command = MatrixCmd::SendFiles {
            metadata: Metadata::Remove,
            send: 1,
            room_id: ROOM.to_owned(),
            files: vec![
                bytes("photo.jpg", "image/jpeg", b"\xff\xd8").into(),
                notes(),
            ],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        };
        // The one thread there is to look at files, too, is busy for as long as it takes.
        let busy = Held::begin().await;
        stage.timelines.handle_in_session(command).await;
        let why = "photo.jpg took too long to process".to_owned();
        assert_eq!(stage.answers(1).await, [(1, Some(why))]);
        busy.end().await;
        assert!(!readied.load(Ordering::SeqCst));
    });
}

/// The file of a recording has a name that the user has never seen.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_message_is_never_called_by_the_name_of_its_file() {
    let scratch = Scratch::new("voice-told");
    let file = scratch.file("matrix-rat-4711.ogg", b"OggS");
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        reading: LONG,
        moment: Duration::ZERO,
        ..Limits::default()
    });
    stage
        .timelines
        .uploads
        .prepare_with(Arc::new(|file, metadata, limit, progress| {
            if let Some(progress) = &progress {
                progress.opened();
            }
            std::thread::sleep(LONG * 2);
            crate::matrix::upload::prepare(file, metadata, limit, None)
        }));
    let voice = OutgoingFile {
        source: crate::upload::Source::Path(file),
        voice: Some(crate::matrix::VoiceMeta {
            duration: Duration::from_secs(1),
            waveform: vec![1],
        }),
    };
    let command = sends(1, ROOM, voice, None);
    stage.timelines.handle_in_session(command).await;
    let mut read = None;
    let why = loop {
        let next = tokio::time::timeout(Duration::from_secs(20), stage.events.recv()).await;
        match next.expect("an answer").expect("the lanes go on") {
            MatrixEvent::SendsWait {
                waiting: Some(waiting),
                ..
            } => {
                if let crate::matrix::LaneStep::Reading(name) = waiting.step {
                    read = Some(name);
                }
            }
            MatrixEvent::FilesNotSent { reason, .. } => break reason,
            _ => {}
        }
    };
    assert_eq!(read.as_deref(), Some("the voice message"));
    assert_eq!(why, "The voice message: reading it is too slow");
}

/// Begins to send a big file, which goes around the send queue.
fn begins(attempt: u32) -> MatrixCmd {
    answers_with_a_big_file(attempt, BOBS)
}

fn answers_with_a_big_file(attempt: u32, to: &str) -> MatrixCmd {
    MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 4,
        attempt,
        room_id: ROOM.to_owned(),
        file: PickedFile::from_bytes("big.pdf", "application/pdf", vec![7; 5_000]),
        caption: Some(text("a caption")),
        reply_to: Some(to.to_owned()),
    })
}

impl Stage {
    /// Something is written that waits for a while, and a big file is behind it.
    async fn a_big_file_waits(&mut self) {
        let held = Duration::from_millis(1000);
        self.timelines.lanes.hold_next(held);
        self.timelines.handle_in_session(says("first this")).await;
        // (It is the first that gets there.)
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.timelines.handle_in_session(begins(1)).await;
        self.uploaded(1).await;
        assert!(self.taken.lock().unwrap().is_empty());
    }

    /// `n` files are with the server, and what follows that had a moment.
    async fn uploaded(&self, n: usize) {
        let there = |request: &&fake::Request| request.path.ends_with("/upload");
        let uploaded = async {
            while self.server.requests().iter().filter(there).count() < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let uploaded = tokio::time::timeout(Duration::from_secs(20), uploaded).await;
        uploaded.expect("the file is uploaded");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    /// How the attempt at a big file ended that ends first.
    async fn upload_ends(&mut self) -> (u32, BigUploadState) {
        let end = async {
            loop {
                if let Some(MatrixEvent::BigUpload(update)) = self.events.recv().await {
                    match update.state {
                        BigUploadState::Encrypting | BigUploadState::Uploading { .. } => {}
                        end => return (update.attempt, end),
                    }
                }
            }
        };
        let end = tokio::time::timeout(Duration::from_secs(20), end).await;
        end.expect("the upload ends")
    }

    /// Everything that the server takes once nothing is on its way any more: `n` messages.
    pub(super) async fn took_no_more_than(&mut self, n: usize) -> Vec<Value> {
        self.took(n).await;
        self.timelines.lanes.empty().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let taken = self.took(n).await;
        assert_eq!(taken.len(), n, "{taken:?}");
        taken
    }
}

/// Its bytes do not go through the queue, and nothing else would hold them back.
#[tokio::test(flavor = "multi_thread")]
async fn a_big_file_is_not_uploaded_while_the_session_is_paused() {
    let mut stage = Stage::open().await;
    let session = ByHand::quick();
    session.pause();
    stage.timelines = stage.timelines.with_door(Door::of(&session));
    stage.timelines.handle_in_session(begins(1)).await;
    tokio::time::sleep(LONG).await;
    let upload = |request: &fake::Request| request.path.ends_with("/media/v3/upload");
    assert!(!stage.server.requests().iter().any(upload));
    session.resume();
    stage.uploaded(1).await;
    assert_eq!(stage.upload_ends().await, (1, BigUploadState::Sent));
}

/// The message about a big file goes in its turn, too, once the file is with the server. Until it
/// is its turn, the upload can be put away.
#[tokio::test(flavor = "multi_thread")]
async fn the_message_about_a_big_file_waits_for_what_was_sent_before() {
    let mut stage = Stage::open().await;
    stage.a_big_file_waits().await;
    assert_eq!(stage.upload_ends().await, (1, BigUploadState::Sent));
    let taken = stage.took_no_more_than(2).await;
    assert_eq!(taken[0]["body"], "first this");
    assert_eq!(taken[1]["filename"], "big.pdf");
    assert_eq!(taken[1]["m.relates_to"]["m.in_reply_to"]["event_id"], BOBS);
    assert_eq!(taken[1]["m.mentions"]["user_ids"], json!([BOB]));

    let mut stage = Stage::open().await;
    stage.a_big_file_waits().await;
    let cancel = MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 4 });
    stage.timelines.handle_in_session(cancel).await;
    let end = BigUploadState::Cancelled { sent: false };
    assert_eq!(stage.upload_ends().await, (1, end));
    let taken = stage.took_no_more_than(1).await;
    assert_eq!(taken[0]["body"], "first this");
}

/// An upload is begun anew while the message of the attempt before it still waits: the file is
/// sent once.
#[tokio::test(flavor = "multi_thread")]
async fn a_big_file_that_is_begun_anew_is_sent_once() {
    let mut stage = Stage::open().await;
    stage.a_big_file_waits().await;
    stage.timelines.handle_in_session(begins(2)).await;
    assert_eq!(stage.upload_ends().await, (2, BigUploadState::Sent));
    let taken = stage.took_no_more_than(2).await;
    assert_eq!(taken[0]["body"], "first this");
    assert_eq!(taken[1]["filename"], "big.pdf");
}

/// A big file is cancelled, or begun anew, while its message waits for the server to send what it
/// answers. Nothing waits for that any more, neither what is sent next nor the file itself.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_waits_behind_a_big_file_that_was_cancelled() {
    let limits = Limits {
        original: Duration::from_secs(60),
        ..Limits::default()
    };
    for again in [false, true] {
        let mut stage = Stage::open().await;
        stage.timelines.lanes.set_limits(limits);
        let command = answers_with_a_big_file(1, NEVER);
        stage.timelines.handle_in_session(command).await;
        stage.uploaded(1).await;
        let next = if again {
            begins(2)
        } else {
            MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 4 })
        };
        stage.timelines.handle_in_session(next).await;
        stage.timelines.handle_in_session(says(THEN)).await;
        let taken = stage.took_no_more_than(1 + usize::from(again)).await;
        let texts = taken.iter().filter(|text| text["body"] == THEN).count();
        assert_eq!(texts, 1, "{taken:?}");
    }
}
