//! The write fence goes up while a window or a command of a room has asked the server whether the
//! room is encrypted. The SDK writes the answer into the store, which may be another page's by then:
//! so nobody waits for it any more, and what is said is what there is to say without it.

use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::{Client, Room};
use serde_json::json;
use tokio::sync::{Semaphore, watch};

use crate::matrix::direct::Door;
use crate::matrix::directory::PreviewMembership;
use crate::matrix::invite::tests::{BOB, ROOM, alice_in, encryption};
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::tests::{commands, next_manage};
use crate::matrix::manage::{Change, ManageCmd, ManageEvent, Manager, head};
use crate::matrix::spaces::fake::{self, Reply, Request, Server};
use crate::matrix::verify::tests::worker_paths;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, PastMessages, PastShared, SecretStoreMode, SyncStatus,
    WorkerOptions, spawn_with,
};

/// The answer to the question whether `room` is encrypted, on its way until `way` has a permit: it
/// is.
fn says_encrypted(room: &str, way: &Arc<Semaphore>, request: &Request) -> Option<Reply> {
    asks(room, request).then(|| {
        let encrypted = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
        Reply::Held(way.clone(), encrypted.to_string())
    })
}

fn asks(room: &str, request: &Request) -> bool {
    let question = format!("/rooms/{room}/state/m.room.encryption");
    request.method == "GET" && request.path.contains(&question)
}

fn asked(server: &Server, room: &str) -> usize {
    let requests = server.requests();
    requests.iter().filter(|seen| asks(room, seen)).count()
}

async fn is_asked(server: &Server, room: &str) {
    let is_asked = async {
        while asked(server, room) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let is_asked = tokio::time::timeout(Duration::from_secs(20), is_asked).await;
    is_asked.expect("the server is asked");
}

/// Alice in [`ROOM`], of which nobody has said yet whether it is encrypted.
struct Stage {
    server: Server,
    _client: Client,
    room: Room,
    fence: watch::Sender<bool>,
    way: Arc<Semaphore>,
    manager: Manager,
    events: MatrixEventRx,
}

impl Stage {
    async fn new() -> Self {
        let way = Arc::new(Semaphore::new(0));
        let held = way.clone();
        let answer = move |request: &Request| says_encrypted(ROOM, &held, request);
        let (server, client, room) = alice_in(Vec::new(), None, answer).await;
        assert!(room.encryption_state().is_unknown());
        let fence = watch::Sender::new(false);
        let (manager, events) = commands(&client, &LeftRooms::default()).await;
        Self {
            server,
            _client: client,
            room,
            manager: manager.with_door(Door::behind(&fence)),
            fence,
            way,
            events,
        }
    }

    /// What `command` says when the fence goes up while it asks. The server answers right after.
    async fn cut_short(&mut self, command: ManageCmd) -> ManageEvent {
        self.manager.handle(command);
        is_asked(&self.server, ROOM).await;
        self.fence.send_replace(true);
        self.way.add_permits(1);
        let said = next_manage(&mut self.events).await;
        let known = self.room.encryption_state();
        assert!(known.is_unknown(), "it was written down: {known:?}");
        said
    }
}

#[tokio::test]
async fn the_preview_of_a_room_does_not_hear_behind_the_write_fence_whether_it_is_encrypted() {
    let mut stage = Stage::new().await;
    let preview = ManageCmd::Preview {
        request: 1,
        target: ROOM.to_owned(),
        via: Vec::new(),
    };
    match stage.cut_short(preview).await {
        ManageEvent::Preview { request: 1, result } => {
            let preview = result.expect("the rest is shown");
            assert_eq!(preview.membership, PreviewMembership::Joined);
            assert_eq!(preview.encrypted, None);
        }
        other => panic!("expected the preview, got {other:?}"),
    }
}

#[tokio::test]
async fn encryption_is_not_enabled_once_the_write_fence_is_up() {
    let mut stage = Stage::new().await;
    let enable = ManageCmd::EnableEncryption {
        room_id: ROOM.to_owned(),
    };
    match stage.cut_short(enable).await {
        ManageEvent::Done { change, result, .. } => {
            assert_eq!(change, Change::EnableEncryption);
            let why = "Could not enable encryption: another tab is in use";
            assert_eq!(result, Err(why.to_owned()));
        }
        other => panic!("expected the refusal, got {other:?}"),
    }
    assert_eq!(stage.server.sent_state(ROOM), []);
}

#[tokio::test]
async fn what_the_invited_can_read_is_not_found_out_behind_the_write_fence() {
    let mut stage = Stage::new().await;
    let look = ManageCmd::PastMessages {
        request: 1,
        room_id: ROOM.to_owned(),
    };
    match stage.cut_short(look).await {
        ManageEvent::PastMessages { request: 1, past } => assert_eq!(past, PastMessages::Unknown),
        other => panic!("expected the answer, got {other:?}"),
    }
}

/// The popup offers to share the past only where the encryption is known, and that stays known.
/// Were it not, nothing would be shared.
#[tokio::test]
async fn an_invitation_shares_nothing_when_the_write_fence_goes_up_first() {
    let mut stage = Stage::new().await;
    let invite = ManageCmd::Invite {
        request: 1,
        room_id: ROOM.to_owned(),
        user_id: BOB.to_owned(),
        share: true,
        despite: None,
    };
    match stage.cut_short(invite).await {
        ManageEvent::Invited { result, .. } => assert_eq!(result, Ok(PastShared::No)),
        other => panic!("expected the invitation, got {other:?}"),
    }
}

#[tokio::test]
async fn the_details_of_a_room_do_not_hear_behind_the_write_fence_whether_it_is_encrypted() {
    let mut stage = Stage::new().await;
    let info = ManageCmd::Info {
        room_id: ROOM.to_owned(),
    };
    match stage.cut_short(info).await {
        ManageEvent::Info { result, .. } => {
            let details = result.expect("the rest is shown");
            assert_eq!(details.encrypted, None);
            assert!(!details.newcomers_read_past);
        }
        other => panic!("expected the details, got {other:?}"),
    }
    stage.manager.stop();
}

/// The details are looked at again whenever something changes, also while the fence is up.
#[tokio::test]
async fn behind_the_write_fence_the_details_of_a_room_say_what_is_known_and_ask_nobody() {
    for known in [true, false] {
        let state = known.then(encryption).into_iter().collect();
        let way = Arc::new(Semaphore::new(0));
        let answer = move |request: &Request| says_encrypted(ROOM, &way, request);
        let (server, client, room) = alice_in(state, None, answer).await;
        let settings = client.notification_settings().await;
        let door = Door::behind(&watch::Sender::new(true));
        let details = head(&room, &door, &settings, None, None, &[]).await;
        assert_eq!(details.encrypted, known.then_some(true));
        assert_eq!(asked(&server, ROOM), 0);
    }
}

/// The commands of a session are behind the fence of its page. (A room joined just now is one of
/// which the sync has not said yet whether it is encrypted.)
#[tokio::test(flavor = "multi_thread")]
async fn a_command_of_the_session_gives_up_when_its_page_puts_up_the_write_fence() {
    const JOINED: &str = "!joined:localhost";
    let way = Arc::new(Semaphore::new(0));
    let held = way.clone();
    let sync = fake::syncing(|answer| (answer == 0).then(|| json!({})));
    let answer = move |request: &Request| {
        if request.method == "POST" && request.path.contains("/join/") {
            return Some(Reply::Json(json!({ "room_id": JOINED }).to_string()));
        }
        says_encrypted(JOINED, &held, request).or_else(|| sync(request))
    };
    let server = Server::answering(json!({}), Box::new(answer)).await;
    let root = crate::matrix::test_folder("while-fenced");
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let (worker, mut events) = spawn_with(worker_paths(&root, "while-fenced"), options);
    worker.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let synced = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    let synced = tokio::time::timeout(Duration::from_secs(30), synced).await;
    synced.expect("the session begins");
    worker.send(MatrixCmd::Manage(ManageCmd::Join {
        request: 1,
        target: JOINED.to_owned(),
        via: Vec::new(),
    }));
    match next_manage(&mut events).await {
        ManageEvent::Opened { result, .. } => assert_eq!(result, Ok(JOINED.to_owned())),
        other => panic!("expected the room, got {other:?}"),
    }
    assert_eq!(asked(&server, JOINED), 0);
    worker.send(MatrixCmd::Manage(ManageCmd::PastMessages {
        request: 2,
        room_id: JOINED.to_owned(),
    }));
    is_asked(&server, JOINED).await;
    worker.arm_write_fence();
    way.add_permits(1);
    match next_manage(&mut events).await {
        ManageEvent::PastMessages { request: 2, past } => assert_eq!(past, PastMessages::Unknown),
        other => panic!("expected the answer, got {other:?}"),
    }
    worker.disarm_write_fence();
    worker.send(MatrixCmd::Shutdown);
    let ends = async { while events.recv().await.is_some() {} };
    let ends = tokio::time::timeout(Duration::from_secs(30), ends).await;
    ends.expect("the worker ends");
    let _ = std::fs::remove_dir_all(&root);
}
