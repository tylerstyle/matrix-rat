//! The same at a real homeserver: what waits in two rooms and in a thread, as the session ends
//! for good and as it waits for a login again.
//!
//! `cargo test waiting_tests -- --ignored --test-threads=1`. Each test makes its own accounts.

use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::{Client, Room};

use super::drafts::drafts_at;
use super::*;
use crate::action::Pane;
use crate::matrix::chaos::{Fault, Proxy, Rule, Tokens};
use crate::matrix::relogin::sign_out;
use crate::matrix::testing::{another_login, homeserver, new_account, trace};
use crate::model::{ItemRef, Message};

const IN_THREAD: &str = "said in the thread";
const NEVER_OPENED: &str = "said in the room that stays closed";

/// Ann's app, another session of hers, and bob, who shares two rooms with her: an open one with
/// a message a thread hangs on, and an encrypted one.
struct AtAServer {
    proxy: Proxy,
    root: PathBuf,
    ann: (String, String),
    elsewhere: Client,
    bob: Client,
    plain: Room,
    encrypted: Room,
    thread: String,
}

impl Drop for AtAServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl AtAServer {
    async fn new(name: &str) -> Self {
        trace();
        let ann = new_account("waitingann").await;
        let (bob, bobs_password) = new_account("waitingbob").await;
        let bob = another_login(&bob, &bobs_password).await;
        let elsewhere = another_login(&ann.0, &ann.1).await;
        let mut rooms = Vec::new();
        for encrypted in [false, true] {
            let mut create = CreateRoom::new();
            create.invite = vec![elsewhere.user_id().unwrap().to_owned()];
            if encrypted {
                let content = RoomEncryptionEventContent::with_recommended_defaults();
                let state = InitialStateEvent::with_empty_state_key(content);
                create.initial_state = vec![state.to_raw_any()];
            }
            let room = bob.create_room(create).await.expect("the room");
            let joined = elsewhere.join_room_by_id(room.room_id()).await;
            joined.expect("ann joins");
            rooms.push(room);
        }
        let encrypted = rooms.pop().unwrap();
        let plain = rooms.pop().unwrap();
        let root = RoomMessageEventContent::text_plain("shall we meet?");
        let root = plain.send(root).await.expect("bob writes");
        let proxy = Proxy::start(&homeserver()).await;
        // (With a refresh token Tuwunel up to 2.1.1 takes a session that was signed out for one
        // that waits for a login again.)
        proxy.tokens(Tokens::Hidden);
        proxy.short_polls(Duration::from_secs(2));
        let folder = format!("mr-waits-at-a-server-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        let _ = std::fs::remove_dir_all(&folder);
        Self {
            proxy,
            root: folder,
            ann,
            elsewhere,
            bob,
            thread: root.response.event_id.to_string(),
            plain,
            encrypted,
        }
    }

    fn cuts_the_connection(&self) {
        self.proxy.add(Rule::on("/", Fault::Reset));
    }

    async fn ann_logs_in(&self, ann: &mut Person) {
        ann.worker.send(MatrixCmd::LoginPassword {
            homeserver: self.proxy.url.clone(),
            username: self.ann.0.clone(),
            password: self.ann.1.clone().into(),
        });
        ann.until("the rooms", has_rooms).await;
    }

    /// The device of ann's app is signed out in her other session.
    async fn signs_the_app_out(&self) {
        let devices = self.elsewhere.devices().await.expect("the devices").devices;
        let mut others = devices.into_iter().map(|device| device.device_id);
        let own = self.elsewhere.device_id().unwrap();
        let app = others.find(|device| device != own).expect("ann's app");
        sign_out(&self.elsewhere, &self.ann.1, &app).await;
    }

    fn plain(&self) -> String {
        self.plain.room_id().to_string()
    }

    fn encrypted(&self) -> String {
        self.encrypted.room_id().to_string()
    }

    /// What the server gives bob of ann's messages in `room`, from the oldest on: their text, or
    /// that they are encrypted.
    async fn written_in(&self, room: &Room) -> Vec<String> {
        let ann = self.elsewhere.user_id().unwrap().as_str();
        let mut options = MessagesOptions::backward();
        options.limit = 100u32.into();
        let page = room.messages(options).await.expect("the messages");
        let events = page.chunk.iter().rev();
        let events = events.map(|event| event.raw().deserialize_as::<Value>().unwrap());
        events
            .filter(|event| event["sender"] == ann)
            .filter_map(|event| match event["type"].as_str()? {
                "m.room.message" => Some(event["content"]["body"].as_str()?.to_owned()),
                "m.room.encrypted" => Some("encrypted".to_owned()),
                _ => None,
            })
            .collect()
    }

    /// Goes on until the server has `count` messages of ann in `room`.
    async fn has(&self, ann: &mut Person, room: &Room, count: usize) -> Vec<String> {
        for _ in 0..120 {
            let there = self.written_in(room).await;
            if there.len() >= count {
                return there;
            }
            ann.goes_on(Duration::from_millis(500)).await;
        }
        panic!("no {count} messages at the server:\n{}", ann.screen());
    }

    /// Ann writes in the thread, in its room and in the other room, without a connection.
    async fn writes_that_wait(&self, ann: &mut Person) {
        ann.opens(&self.plain());
        self.opens_the_thread(ann).await;
        self.cuts_the_connection();
        ann.writes(IN_THREAD);
        ann.until_waits(IN_THREAD).await;
        ann.closes_the_thread();
        ann.writes(WRITTEN);
        ann.until_waits(WRITTEN).await;
        ann.opens(&self.encrypted());
        ann.writes(NEVER_OPENED);
        ann.until_waits(NEVER_OPENED).await;
    }

    /// The thread of bob's message in the open room.
    async fn opens_the_thread(&self, ann: &mut Person) {
        let root = Some(ItemRef::Event(self.thread.clone()));
        let at = |app: &App| shown(app).iter().position(|it| it.item == root);
        ann.until("bob's message", |app| at(app).is_some()).await;
        ann.app.perform(Action::Focus(Pane::Timeline));
        ann.app.timeline.selected = at(&ann.app);
        ann.app.perform(Action::OpenThread);
        assert!(ann.app.thread_open(), "{}", ann.screen());
        ann.app.perform(Action::Focus(Pane::Composer));
    }

    async fn over(self, ann: Person) {
        ann.quits().await;
        let _ = self.bob.matrix_auth().logout().await;
        let _ = self.elsewhere.matrix_auth().logout().await;
    }
}

/// The messages of the open room, or of its thread.
fn shown(app: &App) -> &[Message] {
    let open = app.open_room_id();
    let mut rooms = app.rooms.iter();
    let room = rooms.find(|room| Some(room.id.as_str()) == open);
    room.map_or(&[], |room| &room.messages)
}

impl Person {
    /// For `time`, whatever comes.
    async fn goes_on(&mut self, time: Duration) {
        let end = tokio::time::Instant::now() + time;
        while let Ok(event) = tokio::time::timeout_at(end, self.events.recv()).await {
            self.takes(event.expect("the worker runs"));
            self.app.on_tick();
        }
    }

    fn closes_the_thread(&mut self) {
        self.app.perform(Action::CloseThread);
        assert!(!self.app.thread_open());
        self.app.perform(Action::Focus(Pane::Composer));
    }

    async fn until_waits(&mut self, text: &str) {
        self.until("the message to wait", |app| {
            let waits = |it: &Message| it.body == text && it.state == SendState::Sending;
            shown(app).iter().any(waits) && app.composer.text().is_empty()
        })
        .await;
    }

    async fn until_drafted(&mut self, text: &str) {
        self.until("the draft", |app| app.composer.text() == text)
            .await;
    }
}

/// The app is closed while three messages wait, and started again without a connection: "Log
/// out" counts them all, though one room was not opened since. The device is signed out
/// elsewhere, and the user logs in again: each text is a draft where it was written, the server
/// has none of them, and the next start brings back neither what was sent nor what was not.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_waited_in_two_rooms_and_a_thread_comes_back_after_a_sign_out() {
    let stage = AtAServer::new("for-good").await;
    let (plain, encrypted) = (stage.plain(), stage.encrypted());
    let mut ann = Person::starts(&stage.root);
    stage.ann_logs_in(&mut ann).await;
    stage.writes_that_wait(&mut ann).await;
    ann.quits().await;

    let mut ann = Person::starts(&stage.root);
    ann.app.set_reopen_room(plain.clone());
    ann.until("the rooms", has_rooms).await;
    assert_eq!(ann.app.open_room_id(), Some(&*plain));
    ann.app.perform(Action::OpenSettings);
    ann.until("the answer", |app| app.queued.is_answered())
        .await;
    let says = ann.app.logout_losses().unwrap_or_default();
    assert!(says.contains("3 messages are not sent yet"), "{says}");
    assert!(ann.came_back.is_empty(), "nothing has ended yet");

    stage.signs_the_app_out().await;
    stage.proxy.clear();
    ann.worker.send(MatrixCmd::NudgeSync);
    ann.until("the login screen", at_the_login).await;
    let Some(Modal::Login(form)) = &ann.app.modal else {
        unreachable!();
    };
    assert!(form.reauth.is_none(), "the session has ended for good");

    stage.ann_logs_in(&mut ann).await;
    let told = ann.told().await;
    assert!(told.starts_with("3 messages were still waiting"), "{told}");
    // (Each old store is said by itself.)
    let came_back = ann.came_back.drain(..);
    let came_back = came_back.flat_map(|places| places.expect("it can say where"));
    let mut came_back: Vec<_> = came_back.collect();
    came_back.sort();
    came_back.dedup();
    let mut places = vec![
        (plain.clone(), None),
        (plain.clone(), Some(stage.thread.clone())),
        (encrypted.clone(), None),
    ];
    places.sort();
    assert_eq!(came_back, places);
    for sent in [false, true] {
        ann.opens(&encrypted);
        ann.until_drafted(NEVER_OPENED).await;
        ann.opens(&plain);
        stage.opens_the_thread(&mut ann).await;
        ann.until_drafted(IN_THREAD).await;
        ann.closes_the_thread();
        if sent {
            // Nothing stands above it: what was sent is no draft again.
            ann.writes(AFTER_IT);
            let there = stage.has(&mut ann, &stage.plain, 2).await;
            assert_eq!(there, [WRITTEN, AFTER_IT]);
        } else {
            ann.until_drafted(WRITTEN).await;
            assert!(stage.written_in(&stage.plain).await.is_empty());
            ann.sends().await;
            let there = stage.has(&mut ann, &stage.plain, 1).await;
            assert_eq!(there, [WRITTEN]);
        }
        assert!(stage.written_in(&stage.encrypted).await.is_empty());
        ann.quits().await;
        ann = Person::starts(&stage.root);
        ann.until("the rooms", has_rooms).await;
        assert!(ann.came_back.is_empty(), "it was told already");
    }
    stage.over(ann).await;
}

/// Ann has begun a message in a thread, in its room and in an encrypted room, and starts the
/// app again, which opens the room alone. The device is signed out elsewhere. After the next
/// login all three are there, nothing is said of them, and the server has none. So it is after
/// another end, but for the one she has sent since.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn drafts_in_two_rooms_and_a_thread_come_back_after_a_sign_out() {
    let stage = AtAServer::new("begun").await;
    let (plain, encrypted) = (stage.plain(), stage.encrypted());
    let mut all = vec![
        ((plain.clone(), None), WRITTEN.to_owned()),
        (
            (plain.clone(), Some(stage.thread.clone())),
            IN_THREAD.to_owned(),
        ),
        ((encrypted.clone(), None), NEVER_OPENED.to_owned()),
    ];
    all.sort();
    let mut ann = Person::starts(&stage.root);
    stage.ann_logs_in(&mut ann).await;
    ann.opens(&plain);
    stage.opens_the_thread(&mut ann).await;
    ann.types(IN_THREAD);
    ann.closes_the_thread();
    ann.types(WRITTEN);
    ann.opens(&encrypted);
    ann.types(NEVER_OPENED);
    ann.quits().await;
    assert_eq!(drafts_at(&stage.root).await, all);

    let mut ann = Person::starts(&stage.root);
    for sent in [false, true] {
        ann.app.set_reopen_room(plain.clone());
        ann.until("the rooms", has_rooms).await;
        assert_eq!(ann.app.open_room_id(), Some(&*plain));
        // Before a logout they are named, though two of them were not opened.
        ann.app.perform(Action::OpenSettings);
        ann.until("the answer", |app| app.queued.is_answered())
            .await;
        let says = ann.app.logout_losses().unwrap_or_default();
        let words = format!("{} drafts are not sent yet", all.len());
        assert!(says.contains(&words), "{says}");
        ann.app.modal = None;
        stage.signs_the_app_out().await;
        ann.worker.send(MatrixCmd::NudgeSync);
        ann.until("the login screen", at_the_login).await;
        stage.ann_logs_in(&mut ann).await;
        assert!(!said(&ann.app).contains("waiting"), "{}", said(&ann.app));
        ann.has_drafted(&encrypted, NEVER_OPENED).await;
        ann.opens(&plain);
        stage.opens_the_thread(&mut ann).await;
        ann.until_drafted(IN_THREAD).await;
        ann.closes_the_thread();
        // (Not on the screen: the word is in the names of ann and bob.)
        assert!(!said(&ann.app).contains("waiting"), "{}", said(&ann.app));
        if !sent {
            ann.until_drafted(WRITTEN).await;
            assert!(stage.written_in(&stage.plain).await.is_empty());
            ann.sends().await;
            all.retain(|(_, text)| text != WRITTEN);
        }
        let there = stage.has(&mut ann, &stage.plain, 1).await;
        assert_eq!(there, [WRITTEN]);
        assert!(stage.written_in(&stage.encrypted).await.is_empty());
        ann.quits().await;
        assert_eq!(drafts_at(&stage.root).await, all, "sent: {sent}");
        ann = Person::starts(&stage.root);
    }
    stage.over(ann).await;
}

/// The server ends the session, and it can go on after a login: the form for that says how many
/// messages wait, and after the password each goes out, once and in order.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_waited_in_two_rooms_and_a_thread_goes_out_after_a_login_again() {
    let stage = AtAServer::new("softly").await;
    let mut ann = Person::starts(&stage.root);
    stage.ann_logs_in(&mut ann).await;
    stage.writes_that_wait(&mut ann).await;

    stage.proxy.clear();
    stage.proxy.add(Rule::on("/", Fault::SoftLogout));
    ann.worker.send(MatrixCmd::NudgeSync);
    ann.until("the login screen", at_the_login).await;
    ann.until("the answer", |app| app.queued.is_answered())
        .await;
    let says = ann.app.logout_offer();
    assert!(says.contains("3 messages are not sent yet"), "{says}");
    assert!(stage.written_in(&stage.plain).await.is_empty());
    assert!(stage.written_in(&stage.encrypted).await.is_empty());

    stage.proxy.clear();
    ann.worker.send(MatrixCmd::ReauthPassword {
        password: stage.ann.1.clone().into(),
    });
    ann.until("the rooms", |app| !at_the_login(app) && has_rooms(app))
        .await;
    // What a room sends goes out in its order: after this one nothing of before is to come.
    for (room, waited) in [(&stage.plain, 2), (&stage.encrypted, 1)] {
        ann.opens(room.room_id().as_str());
        ann.until("the messages", |app| !shown(app).is_empty())
            .await;
        ann.writes(AFTER_IT);
        let there = stage.has(&mut ann, room, waited + 1).await;
        match waited {
            2 => assert_eq!(there, [IN_THREAD, WRITTEN, AFTER_IT]),
            _ => assert_eq!(there, ["encrypted", "encrypted"]),
        }
    }
    assert!(ann.came_back.is_empty());
    stage.over(ann).await;
}
