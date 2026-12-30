//! A room that was only just joined, and is opened right before the write fence goes up: whether it is
//! encrypted, which the SDK asks for that, is not written down any more. The room opens once the fence is
//! down. And one that is opened at a message.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::{owned_event_id, room_id};
use matrix_sdk::{Client, EncryptionState, Room};
use matrix_sdk_base::store::RoomLoadSettings;
use matrix_sdk_ui::timeline::{
    self, RoomExt as _, Timeline, TimelineEventFocusThreadMode, TimelineFocus,
};
use serde_json::json;
use tokio::sync::{Semaphore, watch};

use crate::matrix::direct::{Blocked, Door};
use crate::matrix::invite::tests as inviting;
use crate::matrix::rooms::tests::fake_client_with_cache;
use crate::matrix::spaces::fake::{self, Reply, Request, Server};

const LIMIT: Duration = Duration::from_secs(20);

fn asks(request: &Request) -> bool {
    request.path.contains("/state/m.room.encryption")
}

fn asks_around(request: &Request) -> bool {
    request.path.contains("/context/")
}

/// Alice in an encrypted room of which her client does not know that it is.
struct Stage {
    server: Server,
    client: Client,
    room: Room,
    fence: watch::Sender<bool>,
    door: Door,
    way: Arc<Semaphore>,
    /// The messages around one are on their way until there is a permit.
    around: Arc<Semaphore>,
}

impl Stage {
    /// The server's first answer is on its way until there is a permit.
    async fn new() -> Self {
        let way = Arc::new(Semaphore::new(0));
        let (on_its_way, asked) = (way.clone(), AtomicUsize::new(0));
        Self::at(way, move || {
            let answer = json!({ "algorithm": "m.megolm.v1.aes-sha2" }).to_string();
            match asked.fetch_add(1, Ordering::SeqCst) {
                0 => Reply::Held(on_its_way.clone(), answer),
                _ => Reply::Json(answer),
            }
        })
        .await
    }

    async fn at(way: Arc<Semaphore>, answer: impl Fn() -> Reply + Send + Sync + 'static) -> Self {
        let around = Arc::new(Semaphore::new(0));
        let on_its_way = around.clone();
        let hello = json!({
            "type": "m.room.message",
            "room_id": "!r:localhost",
            "event_id": "$there",
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "hello" }
        });
        let hello = json!({ "event": hello, "events_before": [], "events_after": [], "state": [] });
        let server = Server::answering(
            json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                if asks_around(request) {
                    return Some(Reply::Held(on_its_way.clone(), hello.to_string()));
                }
                asks(request).then(&answer)
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let room = client.get_room(room_id!("!r:localhost")).unwrap();
        let fence = watch::Sender::new(false);
        let door = Door::behind(&fence);
        let stage = Self {
            server,
            client,
            room,
            fence,
            door,
            way,
            around,
        };
        stage.knows(EncryptionState::Unknown).await;
        stage
    }

    /// What the client goes by, and what it would after a restart.
    async fn knows(&self, wanted: EncryptionState) {
        let stored = self.client.state_store();
        let stored = stored.get_room_infos(&RoomLoadSettings::default()).await;
        assert_eq!(stored.unwrap().remove(0).encryption_state(), wanted);
        assert_eq!(self.room.encryption_state(), wanted);
    }

    async fn open(&self) -> Result<Timeline, timeline::Error> {
        let builder = || self.room.timeline_builder();
        self.door.open_timeline(builder).await
    }

    /// The same at one of its messages.
    async fn open_there(&self) -> Result<Result<Timeline, timeline::Error>, Blocked> {
        let builder = || {
            self.room
                .timeline_builder()
                .with_focus(TimelineFocus::Event {
                    target: owned_event_id!("$there"),
                    num_context_events: 10,
                    thread_mode: TimelineEventFocusThreadMode::Automatic {
                        hide_threaded_events: true,
                    },
                })
        };
        self.door.open_timeline_at(&self.room, builder).await
    }

    fn asked(&self) -> usize {
        inviting::count(&self.server, asks)
    }

    /// What `opening` says when the fence moves like this as the answer is on its way, which comes right
    /// after.
    async fn while_it_moves<T>(&self, fence: &[bool], opening: impl Future<Output = T>) -> T {
        let cut = async {
            while self.asked() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            for up in fence {
                self.fence.send_replace(*up);
            }
            self.way.add_permits(1);
        };
        let both = async { futures::join!(opening, cut).0 };
        let opened = tokio::time::timeout(LIMIT, both).await;
        opened.expect("it is given up")
    }
}

#[tokio::test]
async fn a_room_that_opens_as_the_write_fence_goes_up_opens_once_that_is_down() {
    let stage = Stage::new().await;
    let mut opening = Box::pin(stage.open());
    let waits = stage.while_it_moves(&[true], &mut opening);
    let waits = tokio::time::timeout(Duration::from_millis(500), waits).await;
    assert!(waits.is_err(), "it does not wait for the fence");
    stage.knows(EncryptionState::Unknown).await;
    assert_eq!(stage.asked(), 1);
    stage.fence.send_replace(false);
    let opened = tokio::time::timeout(LIMIT, opening).await;
    assert!(opened.expect("it goes on").is_ok());
    stage.knows(EncryptionState::Encrypted).await;
    assert_eq!(stage.asked(), 2);
}

/// Then nothing but the fence keeps the old answer out (`matrix::fence`).
#[tokio::test]
async fn whether_a_room_was_encrypted_before_the_write_fence_is_asked_again_after_it() {
    let stage = Stage::new().await;
    let opened = stage.while_it_moves(&[true, false], stage.open()).await;
    assert!(opened.is_ok());
    stage.knows(EncryptionState::Encrypted).await;
    assert_eq!(stage.asked(), 2);
}

/// They are for this timeline alone. And if that is cut short, the SDK opens the message never again.
#[tokio::test]
async fn the_messages_around_one_are_not_asked_for_behind_the_write_fence_but_waited_for() {
    let stage = Stage::new().await;
    let opened = stage.while_it_moves(&[], stage.open()).await;
    assert!(opened.is_ok());
    stage.knows(EncryptionState::Encrypted).await;

    let asked = || inviting::count(&stage.server, asks_around);
    stage.fence.send_replace(true);
    assert!(matches!(stage.open_there().await, Err(Blocked::Fenced)));
    assert_eq!(asked(), 0);
    let mut opening = Box::pin(stage.open_there());
    for is_up in [false, true] {
        stage.fence.send_replace(is_up);
        let waits = tokio::time::timeout(Duration::from_millis(300), &mut opening).await;
        assert!(waits.is_err(), "it is open, up: {is_up}");
        assert_eq!(asked(), 1, "up: {is_up}");
    }
    stage.around.add_permits(1);
    let opened = tokio::time::timeout(LIMIT, opening).await;
    let opened = opened.expect("it goes on").unwrap().unwrap();
    assert!(!opened.items().await.is_empty());
    stage.fence.send_replace(false);
    assert!(matches!(stage.open_there().await, Ok(Ok(_))));
}

/// Whether the room is encrypted is written down, so that is given up as for any other timeline.
#[tokio::test]
async fn a_message_in_a_room_that_was_only_just_joined_is_opened_once_the_write_fence_is_down() {
    for is_down_again in [false, true] {
        let stage = Stage::new().await;
        stage.around.add_permits(1);
        let moves = &[true, false][..if is_down_again { 2 } else { 1 }];
        let opened = stage.while_it_moves(moves, stage.open_there()).await;
        if !is_down_again {
            assert!(matches!(opened, Err(Blocked::Fenced)));
            // (Time enough for the answer to be taken in.)
            tokio::time::sleep(Duration::from_millis(200)).await;
            stage.knows(EncryptionState::Unknown).await;
            assert_eq!(inviting::count(&stage.server, asks_around), 0);
            stage.fence.send_replace(false);
            assert!(matches!(stage.open_there().await, Ok(Ok(_))));
        } else {
            assert!(matches!(opened, Ok(Ok(_))));
        }
        stage.knows(EncryptionState::Encrypted).await;
        assert_eq!(stage.asked(), 2);
    }
}

#[tokio::test]
async fn a_timeline_for_somebody_who_cannot_wait_is_given_up_at_the_write_fence() {
    let stage = Stage::new().await;
    let opening = stage.door.unless_fenced(|| stage.open());
    let opened = stage.while_it_moves(&[true], opening).await;
    assert!(matches!(opened, Err(Blocked::Fenced)));
    // (Time enough for the answer to be taken in.)
    tokio::time::sleep(Duration::from_millis(200)).await;
    stage.knows(EncryptionState::Unknown).await;
    let is_given_up = async || {
        let opening = stage.door.unless_fenced(|| stage.open());
        let opened = tokio::time::timeout(LIMIT, opening).await;
        matches!(opened, Ok(Err(Blocked::Fenced)))
    };
    assert!(is_given_up().await);
    assert_eq!(stage.asked(), 1);
    stage.fence.send_replace(false);
    assert!(stage.open().await.is_ok());
    stage.knows(EncryptionState::Encrypted).await;
    stage.fence.send_replace(true);
    assert!(is_given_up().await, "nor is one of a room that is known");
}

/// A page that was frozen may have no fence any more by the time that anybody looks.
#[tokio::test]
async fn whoever_cannot_wait_has_the_timeline_all_the_same_if_the_write_fence_is_down_again() {
    let stage = Stage::new().await;
    let opening = stage.door.unless_fenced(|| stage.open());
    let opened = stage.while_it_moves(&[true, false], opening).await;
    assert!(matches!(opened, Ok(Ok(_))));
    stage.knows(EncryptionState::Encrypted).await;
    assert_eq!(stage.asked(), 2, "and not with the answer from before");
}

#[tokio::test]
async fn a_room_opens_where_the_server_does_not_say_whether_it_is_encrypted() {
    let no = || {
        let no = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
        Reply::Status(403, no.to_string())
    };
    let stage = Stage::at(Arc::new(Semaphore::new(0)), no).await;
    let opened = tokio::time::timeout(LIMIT, stage.open()).await;
    assert!(matches!(opened, Ok(Ok(_))));
    stage.knows(EncryptionState::Unknown).await;
    assert_eq!(stage.asked(), 1, "it is asked once");
}
