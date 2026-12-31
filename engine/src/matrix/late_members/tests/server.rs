//! Against a real homeserver, with the worker as the app runs it: who can read what ann
//! writes in an encrypted room when others came or went. Continuwuity tells of them in the
//! timeline alone, Tuwunel among the room's state too, so these are for both.
//!
//! `cargo test late_members::tests::server -- --ignored --nocapture --test-threads=1`. Every
//! test makes its own accounts (see `testing::new_account`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::ruma::api::client::membership::invite_user::v3::{
    InvitationRecipient, InviteUserId, Request as InviteRequest,
};
use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::message::{
    OriginalSyncRoomMessageEvent, RoomMessageEventContent,
};
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::{Client, Room};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::matrix::testing::{
    another_login, homeserver, new_account, plain_login, trace, wait_for, worker_paths,
};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, WorkerOptions, spawn_with,
};

mod devices;
mod encrypted_later;

/// The app's folder, gone with the stage, also when a test fails.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Ann, who uses the app, and bob, who comes and goes.
struct Stage {
    ann: MatrixHandle,
    events: MatrixEventRx,
    /// Ann somewhere else: makes the rooms and invites. It never syncs again.
    elsewhere: Client,
    bob: Client,
    /// Bob's name and password.
    bobs: (String, String),
    /// What bob could read.
    read: UnboundedReceiver<String>,
    had: HashSet<String>,
    /// The sessions bob was given the keys of.
    keys: Arc<Mutex<HashSet<String>>>,
    sends: u64,
    /// (Last: the app is told to stop first.)
    root: Folder,
}

fn app(root: &std::path::Path) -> (MatrixHandle, MatrixEventRx) {
    let options = WorkerOptions::app(SecretStoreMode::File, false);
    spawn_with(worker_paths(root, "ann"), options)
}

impl Stage {
    async fn new(what: &str) -> Self {
        Self::at(what, homeserver()).await
    }

    /// With the server at `address` for ann's app.
    async fn at(what: &str, address: String) -> Self {
        trace();
        let (ann_name, ann_password) = new_account("lateann").await;
        let (bob_name, bob_password) = new_account("latebob").await;
        let root = std::env::temp_dir().join(format!("mr-late-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let root = Folder(root);
        let elsewhere = another_login(&ann_name, &ann_password).await;
        let (bob, _) = plain_login(&bob_name, &bob_password).await;
        let (tell, read) = unbounded_channel();
        bob.add_event_handler(move |event: OriginalSyncRoomMessageEvent| {
            let tell = tell.clone();
            async move {
                let _ = tell.send(event.content.body().to_owned());
            }
        });
        let keys = Arc::new(Mutex::new(HashSet::new()));
        let received = bob
            .encryption()
            .room_keys_received_stream()
            .await
            .expect("bob has keys");
        tokio::spawn({
            let keys = keys.clone();
            async move {
                use futures::StreamExt;
                let mut received = std::pin::pin!(received);
                while let Some(infos) = received.next().await {
                    let ids = infos.into_iter().flatten().map(|info| info.session_id);
                    keys.lock().unwrap().extend(ids);
                }
            }
        });
        let (ann, mut events) = app(&root.0);
        ann.send(MatrixCmd::LoginPassword {
            homeserver: address,
            username: ann_name,
            password: ann_password.into(),
        });
        wait_for(&mut events, "ann's rooms", |e| {
            matches!(e, MatrixEvent::CaughtUp)
        })
        .await;
        Self {
            ann,
            events,
            elsewhere,
            bob,
            bobs: (bob_name, bob_password),
            read,
            had: HashSet::new(),
            keys,
            sends: 0,
            root,
        }
    }

    /// An encrypted room with ann alone in it, which her app has.
    async fn room(&mut self, name: &str) -> OwnedRoomId {
        let mut create = CreateRoom::new();
        create.name = Some(name.to_owned());
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room = self.elsewhere.create_room(create).await.expect("a room");
        let id = room.room_id().to_owned();
        wait_for(
            &mut self.events,
            "the room",
            |e| matches!(e, MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == id)),
        )
        .await;
        id
    }

    async fn open(&mut self, room: &RoomId) {
        self.sends += 1;
        let wanted = self.sends;
        self.ann.send(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: wanted,
        });
        wait_for(
            &mut self.events,
            "the open room",
            |e| matches!(e, MatrixEvent::Timeline { generation, .. } if *generation == wanted),
        )
        .await;
        // The list of its members, which opening it may have asked for.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    async fn write(&mut self, room: &RoomId, text: &str) {
        self.sends += 1;
        let number = self.sends;
        self.ann.send(MatrixCmd::Send {
            send: number,
            room_id: room.to_string(),
            message: crate::format::parse(text),
            reply_to: None,
        });
        wait_for(&mut self.events, "the message on its way", |e| match e {
            MatrixEvent::TextQueued(send) => *send == number,
            MatrixEvent::TextNotSent { reason, .. } => panic!("not sent: {reason}"),
            _ => false,
        })
        .await;
    }

    async fn bob_joins(&self, room: &RoomId) -> Room {
        let bob = self.bob.user_id().unwrap().to_owned();
        let recipient = InvitationRecipient::UserId(InviteUserId::new(bob));
        self.elsewhere
            .send(InviteRequest::new(room.to_owned(), recipient))
            .await
            .expect("the invitation");
        self.bob.join_room_by_id(room).await.expect("bob joins")
    }

    /// Bob writes `text`. With `heard` until ann's app has it: then it knows of all before.
    async fn bob_writes(&mut self, room: &Room, text: &str, heard: bool) {
        // Bob syncs beside all this. An answer that the server put together before he joined
        // can come after he did, and the room looks like an invitation to his client until the
        // next one. The SDK refuses before it sends anything, so nothing is written twice.
        // (`bob_joins` does not wait for that: ann would have the time to hear of him.)
        let patience = tokio::time::Instant::now() + Duration::from_secs(10);
        let written = loop {
            let content = RoomMessageEventContent::text_plain(text);
            match room.send(content).await {
                Err(matrix_sdk::Error::WrongRoomState(_))
                    if tokio::time::Instant::now() < patience =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                written => break written,
            }
        };
        written.expect("bob writes");
        if heard {
            // (Unread is enough: ann may not have its key yet.)
            wait_for(
                &mut self.events,
                "bob's message",
                |e| matches!(e, MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == *room.room_id() && r.unread)),
            )
            .await;
        }
    }

    async fn bob_reads(&mut self, text: &str) -> bool {
        let wait = async {
            while !self.had.contains(text) {
                let came = self.read.recv().await.expect("bob listens");
                self.had.insert(came);
            }
        };
        tokio::time::timeout(Duration::from_secs(15), wait)
            .await
            .is_ok()
    }

    async fn stop(&mut self) {
        self.ann.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
    }

    fn start(&mut self) {
        (self.ann, self.events) = app(&self.root.0);
    }

    async fn caught_up(&mut self) {
        wait_for(&mut self.events, "ann's rooms again", |e| {
            matches!(e, MatrixEvent::CaughtUp)
        })
        .await;
    }

    /// The session of the newest encrypted message in `room`, once there are `count`.
    async fn session(&self, room: &RoomId, count: usize) -> String {
        let room = self.elsewhere.get_room(room).expect("ann's room");
        for _ in 0..100 {
            let options = matrix_sdk::room::MessagesOptions::backward();
            let page = room.messages(options).await.expect("the messages");
            let sessions: Vec<String> = page
                .chunk
                .iter()
                .filter_map(|event| {
                    let content: serde_json::Value = event.raw().get_field("content").ok()??;
                    Some(content.get("session_id")?.as_str()?.to_owned())
                })
                .collect();
            if sessions.len() >= count {
                return sessions[0].clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no {count} messages");
    }

    async fn end(mut self) {
        self.stop().await;
        let _ = self.bob.matrix_auth().logout().await;
        let _ = self.elsewhere.matrix_auth().logout().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn who_joins_later_can_read_what_is_written_after() {
    let mut stage = Stage::new("later").await;
    let mut rooms = Vec::new();
    for name in ["Spoken", "Closed", "Open"] {
        rooms.push((name, stage.room(name).await));
    }
    for (name, room) in &rooms {
        stage.open(room).await;
        if *name == "Spoken" {
            stage.write(room, "before bob").await;
            stage.session(room, 1).await;
        }
    }
    for (name, room) in &rooms {
        let there = stage.bob_joins(room).await;
        stage
            .bob_writes(&there, &format!("bob in {name}"), true)
            .await;
    }
    let mut could = HashMap::new();
    for (name, room) in &rooms {
        let text = format!("hello from {name}");
        stage.write(room, &text).await;
        could.insert(*name, stage.bob_reads(&text).await);
    }
    println!("bob, who joined later, could read: {could:?}");
    stage.end().await;
    assert!(could.values().all(|read| *read), "{could:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn who_joined_while_we_were_away_can_read_what_is_written_after() {
    let mut stage = Stage::new("away").await;
    let mut could = HashMap::new();
    // As many messages as come with a room, and more.
    for (name, messages, at_once) in [
        ("few", 3, false),
        ("many", 30, false),
        ("few, at once", 3, true),
    ] {
        let room = stage.room(name).await;
        stage.open(&room).await;
        stage.write(&room, "before bob").await;
        stage.session(&room, 1).await;
        stage.stop().await;
        let there = stage.bob_joins(&room).await;
        for n in 0..messages {
            stage
                .bob_writes(&there, &format!("{name} {n}"), false)
                .await;
        }
        stage.start();
        if at_once {
            wait_for(&mut stage.events, "ann's session", |e| {
                matches!(e, MatrixEvent::LoggedIn { .. })
            })
            .await;
        } else {
            stage.caught_up().await;
        }
        let text = format!("hello again, {name}");
        stage.write(&room, &text).await;
        could.insert(name, stage.bob_reads(&text).await);
    }
    println!("bob, who joined while ann was away, could read: {could:?}");
    stage.end().await;
    assert!(could.values().all(|read| *read), "{could:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_join_heard_before_a_restart_counts_after_it() {
    let mut stage = Stage::new("restart").await;
    let room = stage.room("Restart").await;
    stage.open(&room).await;
    stage.write(&room, "before bob").await;
    let there = stage.bob_joins(&room).await;
    stage.bob_writes(&there, "bob is here", true).await;
    stage.stop().await;
    stage.start();
    stage.caught_up().await;
    stage.write(&room, "after the restart").await;
    let could = stage.bob_reads("after the restart").await;
    stage.end().await;
    assert!(could, "bob cannot read what is written after the restart");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn who_left_gets_no_key_of_what_is_written_after() {
    let mut stage = Stage::new("left").await;
    let room = stage.room("Left").await;
    let there = stage.bob_joins(&room).await;
    stage.bob_writes(&there, "bob is here", true).await;
    stage.open(&room).await;
    stage.write(&room, "with bob").await;
    assert!(stage.bob_reads("with bob").await);
    let before = stage.session(&room, 2).await;
    assert!(stage.keys.lock().unwrap().contains(&before));

    there.leave().await.expect("bob leaves");
    tokio::time::sleep(Duration::from_secs(3)).await;
    stage.write(&room, "without bob").await;
    let after = stage.session(&room, 3).await;
    // The key goes out before the message; what bob is sent he has by now.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let has = stage.keys.lock().unwrap().contains(&after);
    stage.end().await;
    assert!(!has, "bob has the key of a message written after he left");
}
