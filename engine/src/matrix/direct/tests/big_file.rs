//! A big file goes up beside the send queue. What is done for it waits while nothing may go out, what
//! the write fence has cut short is done again, and all of it is in vain in a room that was left.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::room_id;
use matrix_sdk_ui::Timeline;
use matrix_sdk_ui::timeline::RoomExt as _;
use serde_json::json;
use tokio::sync::{Semaphore, watch};

use crate::files::{BrowserThumbnail, PickedFile, VideoMeta};
use crate::matrix::big_upload::{BigUploads, Started};
use crate::matrix::direct::Door;
use crate::matrix::lanes::Lanes;
use crate::matrix::late_devices::LateDevices;
use crate::matrix::late_members::LateMembers;
use crate::matrix::left::LeftRooms;
use crate::matrix::outbox::ByHand;
use crate::matrix::spaces::fake;
use crate::matrix::{BigUploadState, MatrixEvent, MatrixEventRx, matrix_event_channel};
use crate::movie::tests::iphone_mov;
use crate::picture_metadata::Metadata;

/// The question whether a room is encrypted.
const ASKS: &str = "/state/m.room.encryption";
/// The bytes of the file, and then those of the video's small picture.
const UPLOAD: &str = "/media/v3/upload";

/// Long enough for what does not wait.
const A_WHILE: Duration = Duration::from_millis(400);

/// A room of which the store does not know whether it is encrypted, and what a file for it asks.
struct Stage {
    server: fake::Server,
    timeline: Arc<Timeline>,
    lanes: Lanes,
    door: Door,
    session: Arc<ByHand>,
    fence: watch::Sender<bool>,
    left: LeftRooms,
    uploads: BigUploads,
    events: MatrixEventRx,
    /// How many requests there were before the file.
    before: usize,
}

impl Stage {
    /// `happens` is told of each request for the file, and may have an answer to it. Otherwise the
    /// room is not encrypted, and the server takes everything.
    async fn new(
        happens: impl Fn(&fake::Request, &ByHand) -> Option<fake::Reply> + Send + Sync + 'static,
    ) -> Self {
        let (fence, left) = (watch::Sender::new(false), LeftRooms::default());
        let session = Arc::new(ByHand::new(&fence, Duration::ZERO));
        let door = Door::new(
            session.outbox(),
            LateMembers::default(),
            LateDevices::default(),
            left.clone(),
        );
        let is_open = Arc::new(AtomicBool::new(false));
        let (at, open) = (session.clone(), is_open.clone());
        let answer = move |request: &fake::Request| {
            let path = request.path.as_str();
            if !open.load(Ordering::SeqCst) {
                // The SDK asks, too, as the room opens. Nobody tells it.
                let broken = r#"{"errcode":"M_UNKNOWN","error":"no"}"#;
                return path
                    .contains(ASKS)
                    .then(|| fake::Reply::Status(500, broken.into()));
            }
            happens(request, &at).or_else(|| {
                if path.contains(ASKS) {
                    let none = r#"{"errcode":"M_NOT_FOUND","error":"no"}"#;
                    Some(fake::Reply::Status(404, none.into()))
                } else if fake::asks_for_the_limit(request) {
                    Some(fake::Reply::Json(fake::UPLOADS.into()))
                } else if path.contains(UPLOAD) {
                    let uri = r#"{"content_uri":"mxc://localhost/big"}"#;
                    Some(fake::Reply::Json(uri.into()))
                } else if path.contains("/send/") {
                    Some(fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
                } else {
                    None
                }
            })
        };
        let rooms = json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } });
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let client = fake::impatient_client(&server, Duration::from_secs(10)).await;
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        let timeline = Arc::new(
            Door::default()
                .open_timeline(&room, || room.timeline_builder())
                .await
                .unwrap(),
        );
        assert!(room.encryption_state().is_unknown());
        is_open.store(true, Ordering::SeqCst);
        let (events_tx, events) = matrix_event_channel();
        Self {
            before: server.requests().len(),
            uploads: BigUploads::new(client, events_tx.clone()),
            lanes: Lanes::new(events_tx, session.outbox(), Default::default()),
            server,
            timeline,
            door,
            session,
            fence,
            left,
            events,
        }
    }

    /// Begins to send a video that the browser has made a small picture of.
    async fn start(&mut self) {
        let small = BrowserThumbnail {
            width: 320,
            height: 568,
            mime: "image/jpeg",
            bytes: [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3].as_slice().into(),
            blurhash: None,
        };
        let bytes = iphone_mov(b"hvc1", true);
        let video = PickedFile::from_bytes("a.mov", "video/quicktime", bytes);
        let file = Started {
            upload: 1,
            attempt: 1,
            file: video.with_video(VideoMeta {
                width: 720,
                height: 1280,
                duration: None,
                thumbnail: Some(small),
            }),
            caption: None,
            thread: None,
            reply_to: None,
            metadata: Metadata::Keep,
        };
        let (timeline, lanes) = (self.timeline.clone(), self.lanes.clone());
        self.uploads
            .start(file, timeline, lanes, self.door.clone())
            .await;
    }

    /// How often the server was asked for `what` for the file.
    fn asked(&self, what: &str) -> usize {
        let requests = &self.server.requests()[self.before..];
        requests.iter().filter(|r| r.path.contains(what)).count()
    }

    /// The file has not come to an end after a while.
    async fn waits(&mut self) {
        let end = tokio::time::timeout(A_WHILE, self.ends()).await;
        assert!(end.is_err(), "{end:?}");
    }

    async fn ends(&mut self) -> BigUploadState {
        loop {
            let event = self.events.recv().await.expect("the worker goes on");
            if let MatrixEvent::BigUpload(update) = event {
                match update.state {
                    BigUploadState::Encrypting => panic!("the room is not encrypted"),
                    BigUploadState::Uploading { .. } => {}
                    end => return end,
                }
            }
        }
    }

    async fn ends_soon(&mut self) -> BigUploadState {
        let end = tokio::time::timeout(Duration::from_secs(20), self.ends()).await;
        end.expect("it does not wait")
    }
}

/// The page is paused before anything is done, as the server says whether the room is encrypted,
/// and while the bytes go up. The file goes when all that is over.
#[tokio::test]
async fn a_big_file_waits_for_the_end_of_a_pause() {
    let pauses = |request: &fake::Request, session: &ByHand| {
        if request.path.contains(ASKS) || request.path.contains(UPLOAD) {
            session.pause();
        }
        None
    };
    let mut stage = Stage::new(pauses).await;
    stage.session.pause();
    stage.start().await;
    for so_far in [(0, 0), (1, 0), (1, 1)] {
        stage.waits().await;
        assert_eq!((stage.asked(ASKS), stage.asked(UPLOAD)), so_far);
        stage.session.resume();
    }
    assert_eq!(stage.ends_soon().await, BigUploadState::Sent);
    assert_eq!((stage.asked(ASKS), stage.asked(UPLOAD)), (1, 2));
}

/// What the server says to that is written down, so nobody hears it any more once another page has
/// the place, nor if it has had it for a moment. That is no reason to lose the file.
#[tokio::test]
async fn whether_the_room_of_a_big_file_is_encrypted_is_asked_again_after_the_write_fence() {
    for at_once in [false, true] {
        let way = Arc::new(Semaphore::new(0));
        let (held, first) = (way.clone(), AtomicBool::new(true));
        // (It says otherwise later, so that it can be told which of the answers was heard.)
        let holds = move |request: &fake::Request, _: &ByHand| {
            let encrypted = r#"{"algorithm":"m.megolm.v1.aes-sha2"}"#.to_owned();
            let holds = request.path.contains(ASKS) && first.swap(false, Ordering::SeqCst);
            holds.then(|| fake::Reply::Held(held.clone(), encrypted))
        };
        let mut stage = Stage::new(holds).await;
        stage.start().await;
        let is_asked = async {
            while stage.asked(ASKS) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let is_asked = tokio::time::timeout(Duration::from_secs(20), is_asked).await;
        is_asked.expect("the server is asked");
        stage.fence.send_replace(true);
        if at_once {
            stage.fence.send_replace(false);
            way.add_permits(1);
        } else {
            way.add_permits(1);
            stage.waits().await;
            let known = stage.timeline.room().encryption_state();
            assert!(known.is_unknown(), "it was written down: {known:?}");
            assert_eq!((stage.asked(ASKS), stage.asked(UPLOAD)), (1, 0));
            stage.fence.send_replace(false);
        }
        assert_eq!(stage.ends_soon().await, BigUploadState::Sent);
        assert_eq!((stage.asked(ASKS), stage.asked(UPLOAD)), (2, 2));
    }
}

/// Whatever the file waited for, nothing more is asked of the server then.
#[tokio::test]
async fn nothing_is_done_for_a_big_file_whose_room_was_left_while_it_waited() {
    for waits_after in [None, Some(ASKS), Some(UPLOAD)] {
        let pauses = move |request: &fake::Request, session: &ByHand| {
            if waits_after.is_some_and(|after| request.path.contains(after)) {
                session.pause();
            }
            None
        };
        let mut stage = Stage::new(pauses).await;
        if waits_after.is_none() {
            stage.session.pause();
        }
        stage.start().await;
        stage.waits().await;
        assert_eq!(waits_after.is_none(), stage.asked("") == 0);
        let before = stage.server.requests().len();
        stage.left.mark(stage.timeline.room().room_id());
        stage.session.resume();
        let gone = "you are not in this room any more".to_owned();
        let label = format!("{waits_after:?}");
        assert_eq!(
            stage.ends_soon().await,
            BigUploadState::Failed(gone),
            "{label}"
        );
        assert_eq!(stage.server.requests().len(), before, "{label}");
    }
}
