//! A room that was only just joined, and is opened right before the write fence goes up: whether it
//! is encrypted, which the SDK asks for that, is not written down any more, as the stores are another
//! page's then. The room opens once they are ours again.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::room_id;
use matrix_sdk::{Client, EncryptionState, Room};
use matrix_sdk_base::store::RoomLoadSettings;
use matrix_sdk_ui::timeline::{self, RoomExt as _, Timeline};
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

/// Alice in an encrypted room of which her client does not know that it is.
struct Stage {
    server: Server,
    client: Client,
    room: Room,
    fence: watch::Sender<bool>,
    door: Door,
    way: Arc<Semaphore>,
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
        let server = Server::answering(
            json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } }),
            Box::new(move |request| asks(request).then(&answer)),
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
        self.door.open_timeline(&self.room, builder).await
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

/// Another page has had the stores meanwhile, however short that was.
#[tokio::test]
async fn whether_a_room_was_encrypted_before_the_write_fence_is_asked_again_after_it() {
    let stage = Stage::new().await;
    let opened = stage.while_it_moves(&[true, false], stage.open()).await;
    assert!(opened.is_ok());
    stage.knows(EncryptionState::Encrypted).await;
    assert_eq!(stage.asked(), 2);
}

#[tokio::test]
async fn a_room_that_is_known_opens_behind_the_write_fence_and_nobody_is_asked() {
    let stage = Stage::new().await;
    let opened = stage.while_it_moves(&[], stage.open()).await;
    assert!(opened.is_ok());
    stage.knows(EncryptionState::Encrypted).await;
    stage.fence.send_replace(true);
    let opening = stage.door.unless_fenced(&stage.room, stage.open());
    let opened = tokio::time::timeout(LIMIT, opening).await;
    assert!(matches!(opened, Ok(Ok(Ok(_)))));
    assert_eq!(stage.asked(), 1);
}

#[tokio::test]
async fn a_timeline_for_somebody_who_cannot_wait_is_given_up_at_the_write_fence() {
    let stage = Stage::new().await;
    let opening = stage.door.unless_fenced(&stage.room, stage.open());
    let opened = stage.while_it_moves(&[true], opening).await;
    assert!(matches!(opened, Err(Blocked::Fenced)));
    // (Time enough for the answer to be taken in.)
    tokio::time::sleep(Duration::from_millis(200)).await;
    stage.knows(EncryptionState::Unknown).await;
    let opening = stage.door.unless_fenced(&stage.room, stage.open());
    let opened = tokio::time::timeout(LIMIT, opening).await;
    assert!(matches!(opened, Ok(Err(Blocked::Fenced))));
    assert_eq!(stage.asked(), 1);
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
