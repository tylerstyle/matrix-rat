//! Against a real homeserver, with the worker as the app runs it: a device the server
//! forgot (signed out from another session, or by a change of the password), on which the
//! user then logs in again. Can others still write to it, and does it still count as
//! verified for them? (Where the server has lost its keys, `matrix::own_keys` mends that.)
//!
//! `cargo test matrix::relogin -- --ignored --nocapture --test-threads=1`. Every test makes
//! its own accounts and prints what it found.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::time::Duration;

use futures::FutureExt;
use matrix_sdk::ruma::api::client::device::delete_devices;
use matrix_sdk::ruma::api::client::keys::{claim_keys, get_keys};
use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRoom, RoomPreset};
use matrix_sdk::ruma::api::client::session::logout_all;
use matrix_sdk::ruma::api::client::uiaa::{
    AuthData, MatrixUserIdentifier, Password, UserIdentifier,
};
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::message::{
    OriginalSyncRoomMessageEvent, RoomMessageEventContent,
};
use matrix_sdk::ruma::{OneTimeKeyAlgorithm, OwnedDeviceId, OwnedEventId, OwnedUserId, RoomId};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::deserialized_responses::EncryptionInfo;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;

use super::chaos::{Fault, Proxy, Rule, Tokens};
use super::{
    DeviceTrust, Identity, MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, OwnKeys,
    SecretStoreMode, SetUpOutcome, VerifyCmd, WorkerOptions, spawn_with,
};
use crate::matrix::testing::{
    another_login, homeserver, new_account, plain_login, trace, wait_for, worker_paths,
};
use crate::model::{ItemRef, MsgKind};

/// How long a message may take to come and to get its key.
const PATIENCE: Duration = Duration::from_secs(20);

/// How the server is made to forget the device of ann's app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Signed out in the list of sessions of another one (`POST /delete_devices`).
    SignedOut,
    /// "Log out everywhere" on another one (`POST /logout/all`).
    Everywhere,
    /// The password was changed on another one, which logs all others out.
    NewPassword,
    /// It is not: only its tokens are no longer taken (a soft logout as the specification
    /// has it), and the server keeps the device with its keys.
    TokensOnly,
    /// Signed out elsewhere, and the app keeps the device: what Tuwunel up to 2.1.1 makes of
    /// [`Way::SignedOut`] by its answers, on any server.
    KeptHere,
}

/// The app's look at its own keys names the device it asks for, which the SDK's questions do
/// not.
fn on_own_look(fault: Fault) -> Rule {
    Rule::on("/keys/query", fault).method("POST").body("[\"")
}

/// The next look finds none: also with Continuwuity, which gives the keys of a device it
/// forgot out again once there is a login on it.
fn no_keys_at_the_next_look() -> Rule {
    on_own_look(Fault::Says("{\"device_keys\":{}}")).times(1)
}

/// What the server hands out of a device to others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OnServer {
    /// Its keys: without them nobody encrypts for it.
    keys: bool,
    /// The signature of the account's identity on them.
    signed: bool,
    /// A key to begin talking to it.
    to_begin: bool,
}

const ALL_THERE: OnServer = OnServer {
    keys: true,
    signed: true,
    to_begin: true,
};

/// What ann's app shows of a message.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Read,
    Locked(Option<&'static str>),
    Nothing,
}

/// What was found, in the order it was looked at.
#[derive(Debug)]
#[expect(dead_code, reason = "printed, for whoever runs the test")]
struct Found {
    way: Way,
    before: OnServer,
    signed_out: OnServer,
    /// What the app said when its session ended, and whether it keeps the device.
    said: String,
    asked_again: bool,
    same_device: bool,
    after_login: OnServer,
    /// How the app's own device stands, by the app.
    trust: Option<DeviceTrust>,
    /// Whether bob takes the device for one of ann's, and for signed by her.
    bob_knows: Option<bool>,
    /// Bob to ann and ann to bob: at once, with new keys of the room, after a restart of
    /// the app, after many syncs.
    ann_reads: Vec<(&'static str, Shown)>,
    /// With what bob's client makes of the device it came from.
    bob_reads: Vec<(&'static str, Option<String>)>,
    at_last: OnServer,
    /// What the app said of its keys on the server since the login, over the restart.
    own_keys: Vec<OwnKeys>,
    /// What the app told since the login (the names of the events, and what they said).
    told: BTreeSet<String>,
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Stage {
    proxy: Proxy,
    ann: MatrixHandle,
    events: MatrixEventRx,
    ann_name: String,
    ann_id: OwnedUserId,
    password: String,
    elsewhere: Client,
    bob: Client,
    bobs_sync: JoinHandle<()>,
    /// Bob's side of the room they share.
    room: Room,
    read: UnboundedReceiver<(String, String)>,
    had: BTreeMap<String, String>,
    number: u64,
    trust: Option<DeviceTrust>,
    /// One after the other, each as often as it changed.
    own_keys: Vec<OwnKeys>,
    told: BTreeSet<String>,
    /// (Last: the app is told to stop first.)
    root: Folder,
}

fn app(root: &std::path::Path) -> (MatrixHandle, MatrixEventRx) {
    let options = WorkerOptions::app(SecretStoreMode::File, false);
    spawn_with(worker_paths(root, "ann"), options)
}

fn proof(user: &OwnedUserId, password: &str, session: Option<String>) -> AuthData {
    let mut auth = Password::new(
        UserIdentifier::Matrix(MatrixUserIdentifier::new(user.to_string())),
        password.to_owned(),
    );
    auth.session = session;
    AuthData::Password(auth)
}

/// Signs `device` out in the list of sessions of `elsewhere`, another session of the account.
pub(super) async fn sign_out(elsewhere: &Client, password: &str, device: &OwnedDeviceId) {
    let user = elsewhere.user_id().expect("logged in").to_owned();
    let mut ask = delete_devices::v3::Request::new(vec![device.clone()]);
    let refused = elsewhere
        .send(ask.clone())
        .await
        .expect_err("the password is asked for");
    let session = refused
        .as_uiaa_response()
        .expect("the ways")
        .session
        .clone();
    ask.auth = Some(proof(&user, password, session));
    elsewhere.send(ask).await.expect("signed out");
}

fn json(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap()
}

impl Stage {
    /// Ann's app with an identity of its own, another session of hers, and bob, who shares
    /// an encrypted room with her.
    async fn new(what: &str, tokens: Tokens) -> Self {
        trace();
        let (ann_name, password) = new_account("reloginann").await;
        let (bob_name, bob_password) = new_account("reloginbob").await;
        let root = std::env::temp_dir().join(format!("mr-relogin-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let root = Folder(root);
        let proxy = Proxy::start(&homeserver()).await;
        proxy.tokens(tokens);
        proxy.short_polls(Duration::from_secs(2));
        let (ann, mut events) = app(&root.0);
        ann.send(MatrixCmd::LoginPassword {
            homeserver: proxy.url.clone(),
            username: ann_name.clone(),
            password: password.clone().into(),
        });
        wait_for(
            &mut events,
            "no identity yet",
            |e| matches!(e, MatrixEvent::Security(s) if s.identity == Identity::Missing),
        )
        .await;
        ann.send(MatrixCmd::Verification(VerifyCmd::SetUp {
            password: Some(password.clone().into()),
        }));
        let (mut set_up, mut verified) = (false, false);
        wait_for(&mut events, "ann's identity", |e| {
            match e {
                MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done) => set_up = true,
                MatrixEvent::Security(s) => verified = s.device == DeviceTrust::Verified,
                _ => {}
            }
            set_up && verified
        })
        .await;

        let elsewhere = another_login(&ann_name, &password).await;
        let ann_id = elsewhere.user_id().unwrap().to_owned();
        let (bob, bobs_sync) = plain_login(&bob_name, &bob_password).await;
        let (tell, read) = unbounded_channel();
        bob.add_event_handler(
            move |event: OriginalSyncRoomMessageEvent, info: Option<EncryptionInfo>| {
                let tell = tell.clone();
                async move {
                    let from = info.map(|info| format!("{:?}", info.verification_state));
                    let body = event.content.body().to_owned();
                    let _ = tell.send((body, from.unwrap_or_default()));
                }
            },
        );
        let mut create = CreateRoom::new();
        // (Open to all. Had ann's app heard of an invitation before she joined elsewhere, the room
        // could look like one for half a minute more, see `still_joined`: an invitation is not
        // opened, and nothing bob writes is shown.)
        create.preset = Some(RoomPreset::PublicChat);
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room = bob.create_room(create).await.expect("the room");
        elsewhere
            .join_room_by_id(room.room_id())
            .await
            .expect("ann joins");
        let mut stage = Self {
            proxy,
            ann,
            events,
            ann_name,
            ann_id,
            password,
            elsewhere,
            bob,
            bobs_sync,
            room,
            read,
            had: BTreeMap::new(),
            number: 0,
            trust: Some(DeviceTrust::Verified),
            own_keys: Vec::new(),
            told: BTreeSet::new(),
            root,
        };
        let room = stage.room.room_id().to_owned();
        assert!(stage.listed(&room).await, "ann's app has the room");
        stage
    }

    /// Ann's next events until `wanted` takes one, which is handed back; nothing if none
    /// comes in time. What they say is noted.
    async fn next(
        &mut self,
        limit: Duration,
        mut wanted: impl FnMut(&MatrixEvent) -> bool,
    ) -> Option<MatrixEvent> {
        let end = tokio::time::Instant::now() + limit;
        loop {
            let event = tokio::time::timeout_at(end, self.events.recv())
                .await
                .ok()?
                .expect("the worker stopped");
            if let MatrixEvent::Security(security) = &event {
                self.trust = Some(security.device);
                self.own_keys.push(security.own_keys);
                self.own_keys.dedup();
            }
            let name = format!("{event:?}");
            let name = name
                .split(|c: char| !c.is_alphanumeric())
                .next()
                .unwrap_or_default();
            self.told.insert(match &event {
                MatrixEvent::Error(said)
                | MatrixEvent::ActionFailed(said)
                | MatrixEvent::LoginFailed(said) => format!("{name}: {said}"),
                _ => name.to_owned(),
            });
            if wanted(&event) {
                return Some(event);
            }
        }
    }

    /// Ann's app has `room` as one she is in.
    async fn listed(&mut self, room: &RoomId) -> bool {
        self.next(Duration::from_secs(60), |event| {
            let MatrixEvent::Rooms(rooms) = event else {
                return false;
            };
            rooms.iter().any(|r| r.id == *room && !r.is_pending())
        })
        .await
        .is_some()
    }

    /// The device of ann's app, as the last login answer names it.
    fn device(&self) -> OwnedDeviceId {
        let logins = self.proxy.answers("/login");
        let last = logins
            .iter()
            .rfind(|answer| answer.status == 200 && !answer.body.is_empty())
            .expect("a login");
        let answer: serde_json::Value = serde_json::from_slice(&last.body).unwrap();
        answer["device_id"].as_str().expect("a device").into()
    }

    /// What the server tells bob of `device`.
    async fn on_server(&self, device: &OwnedDeviceId) -> OnServer {
        let mut ask = get_keys::v3::Request::new();
        ask.device_keys.insert(self.ann_id.clone(), Vec::new());
        let answer = self.bob.send(ask).await.expect("the keys");
        let keys = answer
            .device_keys
            .get(&self.ann_id)
            .and_then(|devices| devices.get(device))
            .map(|keys| json(keys.json().get()));
        let signer = answer
            .self_signing_keys
            .get(&self.ann_id)
            .map(|key| json(key.json().get()))
            .and_then(|key| Some(key["keys"].as_object()?.keys().next()?.to_owned()));
        let signed = keys.as_ref().zip(signer).is_some_and(|(keys, signer)| {
            !keys["signatures"][self.ann_id.as_str()][signer.as_str()].is_null()
        });
        let wanted = BTreeMap::from([(
            self.ann_id.clone(),
            BTreeMap::from([(device.clone(), OneTimeKeyAlgorithm::SignedCurve25519)]),
        )]);
        let claimed = self
            .bob
            .send(claim_keys::v3::Request::new(wanted))
            .await
            .expect("an answer");
        let to_begin = claimed
            .one_time_keys
            .get(&self.ann_id)
            .and_then(|devices| devices.get(device))
            .is_some_and(|keys| !keys.is_empty());
        OnServer {
            keys: keys.is_some(),
            signed,
            to_begin,
        }
    }

    /// Bob writes, and what ann's app shows of it.
    async fn bob_to_ann(&mut self, text: &str) -> Shown {
        let sent = self.bob_writes(text).await;
        self.ann_shows(&sent, text).await
    }

    async fn bob_writes(&self, text: &str) -> OwnedEventId {
        let text = RoomMessageEventContent::text_plain(text);
        let sent = self.room.send(text).await.expect("bob writes");
        sent.response.event_id
    }

    /// What ann's app shows of the message `sent` with `text`.
    async fn ann_shows(&mut self, sent: &OwnedEventId, text: &str) -> Shown {
        let wanted = ItemRef::Event(sent.to_string());
        self.number += 1;
        let number = self.number;
        self.ann.send(MatrixCmd::OpenRoom {
            room_id: self.room.room_id().to_string(),
            generation: number,
        });
        let mut shown = Shown::Nothing;
        self.next(PATIENCE, |event| {
            if let MatrixEvent::Timeline {
                generation,
                messages,
                ..
            } = event
                && *generation == number
                && let Some(message) = messages.iter().find(|m| m.item.as_ref() == Some(&wanted))
            {
                shown = if message.kind == MsgKind::Undecryptable {
                    Shown::Locked(message.utd.map(|why| why.text()))
                } else if message.body == text {
                    Shown::Read
                } else {
                    Shown::Nothing
                };
            }
            shown == Shown::Read
        })
        .await;
        shown
    }

    /// Ann writes in the app; if bob can read it, what his client makes of her device.
    async fn ann_to_bob(&mut self, text: &str) -> Option<String> {
        self.number += 1;
        self.ann.send(MatrixCmd::Send {
            send: self.number,
            room_id: self.room.room_id().to_string(),
            message: crate::format::parse(text),
            reply_to: None,
        });
        let wait = async {
            while !self.had.contains_key(text) {
                let (body, from) = self.read.recv().await.expect("bob listens");
                self.had.insert(body, from);
            }
        };
        let _ = tokio::time::timeout(PATIENCE, wait).await;
        self.had.get(text).cloned()
    }

    async fn forget_device(&mut self, way: Way, device: &OwnedDeviceId) {
        match way {
            Way::SignedOut | Way::KeptHere => {
                if way == Way::KeptHere {
                    // Bob has just taken a key to begin with. A new one that is still on its way
                    // would arrive after the login, and Continuwuity would count them again.
                    self.syncs(6).await;
                    self.proxy.add(Rule::on("/", Fault::SoftLogout));
                }
                sign_out(&self.elsewhere, &self.password, device).await;
            }
            Way::Everywhere => {
                self.elsewhere
                    .send(logout_all::v3::Request::new())
                    .await
                    .expect("logged out everywhere");
            }
            Way::NewPassword => {
                let new = format!("{}-new", self.password);
                let account = self.elsewhere.account();
                let refused = account
                    .change_password(&new, None)
                    .await
                    .expect_err("the password is asked for");
                let session = refused
                    .as_uiaa_response()
                    .expect("the ways")
                    .session
                    .clone();
                let auth = proof(&self.ann_id, &self.password, session);
                account
                    .change_password(&new, Some(auth))
                    .await
                    .expect("a new password");
                self.password = new;
            }
            Way::TokensOnly => {
                for path in ["/refresh", "/sync"] {
                    let rule = Rule::on(path, Fault::SoftLogout).method("POST").times(1);
                    self.proxy.add(rule);
                }
            }
        }
    }

    /// Whether ann's app keeps its device after the end of its session, and what it said.
    async fn end_of_session(&mut self) -> (bool, String) {
        let ended = self
            .next(Duration::from_secs(90), |event| {
                matches!(
                    event,
                    MatrixEvent::NeedReauth { .. } | MatrixEvent::NeedLogin { .. }
                )
            })
            .await
            .expect("the end of the session");
        self.proxy.clear();
        match ended {
            MatrixEvent::NeedReauth { reason, .. } => (true, reason),
            MatrixEvent::NeedLogin { reason } => (false, reason.unwrap_or_default()),
            _ => unreachable!(),
        }
    }

    async fn log_in_again(&mut self, again: bool) {
        let password = self.password.clone().into();
        self.ann.send(if again {
            MatrixCmd::ReauthPassword { password }
        } else {
            MatrixCmd::LoginPassword {
                homeserver: self.proxy.url.clone(),
                username: self.ann_name.clone(),
                password,
            }
        });
        self.caught_up().await;
    }

    async fn caught_up(&mut self) {
        self.next(Duration::from_secs(60), |event| {
            matches!(event, MatrixEvent::CaughtUp)
        })
        .await
        .expect("ann's rooms again");
    }

    /// Until ann's app has had `count` more answers to its syncs.
    async fn syncs(&mut self, count: usize) {
        let goal = self.proxy.answers("/sync").len() + count;
        for _ in 0..600 {
            if self.proxy.answers("/sync").len() >= goal {
                return;
            }
            self.next(Duration::from_millis(200), |_| false).await;
        }
        panic!("no {count} syncs in time");
    }

    /// Whether bob, who asks the server anew, has the device, and as one signed by ann.
    async fn known_to_bob(&self, device: &OwnedDeviceId) -> Option<bool> {
        let encryption = self.bob.encryption();
        let _ = crate::matrix::direct::identity_now(&self.bob, &self.ann_id).await;
        encryption
            .get_device(&self.ann_id, device)
            .await
            .expect("bob's store")
            .map(|device| device.is_cross_signed_by_owner())
    }

    /// Bob makes a new key for the room, which goes to the devices he knows of now.
    async fn new_key(&self) {
        self.room.discard_room_key().await.expect("a new key");
    }

    async fn stop(&mut self) {
        self.ann.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
    }

    /// The app is stopped, and the two others are logged out.
    async fn over(mut self) {
        let end = async {
            self.stop().await;
            self.bobs_sync.abort();
            let _ = self.bob.matrix_auth().logout().await;
            let _ = self.elsewhere.matrix_auth().logout().await;
        };
        let _ = tokio::time::timeout(PATIENCE * 3, end).await;
    }
}

/// Plays on a stage of its own, which is cleared also after a play that failed.
async fn on_stage<T>(what: &str, tokens: Tokens, play: impl AsyncFnOnce(&mut Stage) -> T) -> T {
    let mut stage = Stage::new(what, tokens).await;
    let played = AssertUnwindSafe(play(&mut stage)).catch_unwind().await;
    stage.over().await;
    played.unwrap_or_else(|why| std::panic::resume_unwind(why))
}

/// The whole way: before, the end of the session, the login again, and what can be read
/// after it.
async fn found(what: &str, way: Way, tokens: Tokens) -> Found {
    on_stage(what, tokens, async |stage: &mut Stage| {
        whole_way(stage, way).await
    })
    .await
}

async fn whole_way(stage: &mut Stage, way: Way) -> Found {
    let device = stage.device();
    assert_eq!(stage.bob_to_ann("before").await, Shown::Read, "before");
    assert!(stage.ann_to_bob("ann before").await.is_some(), "before");
    let before = stage.on_server(&device).await;

    stage.forget_device(way, &device).await;
    let signed_out = stage.on_server(&device).await;
    let (asked_again, said) = stage.end_of_session().await;
    if way == Way::KeptHere {
        stage.proxy.add(no_keys_at_the_next_look());
    }
    stage.told.clear();
    stage.own_keys.clear();
    stage.log_in_again(asked_again).await;
    let now = stage.device();
    // Whatever goes up by itself after a login has gone up by then.
    stage.syncs(6).await;
    let after_login = stage.on_server(&now).await;
    println!("== {way:?}: device kept {asked_again}, before {before:?}");
    println!("== signed out {signed_out:?}, after the login {after_login:?}");

    if way == Way::KeptHere {
        // (Continuwuity tells nobody that it knows the device again. Tuwunel does: see the ways
        // that lead there by themselves.)
        let _ = stage.known_to_bob(&now).await;
    }
    let at_once = stage.bob_to_ann("at once").await;
    let bob_at_once = stage.ann_to_bob("ann at once").await;
    let bob_knows = stage.known_to_bob(&now).await;
    stage.new_key().await;
    let with_new_key = stage.bob_to_ann("a new key").await;

    stage.stop().await;
    (stage.ann, stage.events) = app(&stage.root.0);
    stage.caught_up().await;
    stage.syncs(6).await;
    stage.new_key().await;
    let restarted = stage.bob_to_ann("a restart").await;
    let bob_restarted = stage.ann_to_bob("ann a restart").await;

    // As many as the two syncs of the app have in an hour.
    stage.proxy.short_polls(Duration::from_millis(100));
    stage.syncs(240).await;
    let _ = stage.known_to_bob(&now).await;
    stage.new_key().await;
    let later = stage.bob_to_ann("many syncs").await;
    let bob_later = stage.ann_to_bob("ann many syncs").await;

    let at_last = stage.on_server(&now).await;
    let found = Found {
        way,
        before,
        signed_out,
        said,
        asked_again,
        same_device: now == device,
        after_login,
        trust: stage.trust,
        bob_knows,
        ann_reads: vec![
            ("at once", at_once),
            ("a new key", with_new_key),
            ("a restart", restarted),
            ("many syncs", later),
        ],
        bob_reads: vec![
            ("at once", bob_at_once),
            ("a restart", bob_restarted),
            ("many syncs", bob_later),
        ],
        at_last,
        own_keys: std::mem::take(&mut stage.own_keys),
        told: std::mem::take(&mut stage.told),
    };
    println!("{found:#?}");
    found
}

/// Others can write to the device, and what it writes can be read, as before.
fn as_before(found: &Found) {
    assert_eq!(found.before, ALL_THERE, "before");
    assert!(
        found.after_login.keys && found.after_login.to_begin,
        "the server has the keys of the device: {:?}",
        found.after_login
    );
    assert!(
        found
            .ann_reads
            .iter()
            .all(|(_, shown)| *shown == Shown::Read),
        "ann reads bob: {:?}",
        found.ann_reads
    );
    assert!(
        found.bob_reads.iter().all(|(_, read)| read.is_some()),
        "bob reads ann: {:?}",
        found.bob_reads
    );
    if found.same_device {
        assert_eq!(found.at_last, ALL_THERE, "still signed by its owner");
        assert_eq!(found.trust, Some(DeviceTrust::Verified));
        // (Bob has not compared ann's identity with her. Beside that there is no doubt.)
        let doubts = found.bob_reads.iter().filter_map(|(_, from)| from.as_ref());
        for from in doubts {
            assert!(from.contains("UnverifiedIdentity"), "for bob: {from}");
        }
    }
    // Told where there was something to mend, and not again after the restart.
    let mended = found.same_device && (!found.signed_out.keys || found.way == Way::KeptHere);
    let told = found.own_keys.iter();
    let told = told.filter(|keys| **keys == OwnKeys::SentAgain).count();
    assert_eq!(told, usize::from(mended), "{:?}", found.own_keys);
    assert_eq!(found.own_keys.last(), Some(&OwnKeys::There));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_signed_out_elsewhere_can_be_written_to_after_a_login_again() {
    as_before(&found("out", Way::SignedOut, Tokens::AsGiven).await);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_signed_out_elsewhere_without_a_refresh_token_can_be_written_to_again() {
    as_before(&found("plain", Way::SignedOut, Tokens::Hidden).await);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_logged_out_with_all_others_can_be_written_to_after_a_login_again() {
    as_before(&found("all", Way::Everywhere, Tokens::AsGiven).await);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_logged_out_by_a_new_password_can_be_written_to_after_a_login_again() {
    as_before(&found("password", Way::NewPassword, Tokens::AsGiven).await);
}

/// Beside the others: here the server has the keys all along, and nothing is to be mended.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_whose_tokens_alone_were_taken_back_can_be_written_to_after_a_login_again() {
    let found = found("tokens", Way::TokensOnly, Tokens::AsGiven).await;
    assert!(found.same_device, "the device is kept");
    assert_eq!(found.signed_out, ALL_THERE, "the server keeps it, too");
    as_before(&found);
}

/// The mend as such, the same on every server.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_that_the_server_forgot_and_the_app_kept_can_be_written_to_again() {
    let found = found("kept", Way::KeptHere, Tokens::AsGiven).await;
    assert!(found.same_device, "the device is kept");
    as_before(&found);
}

/// A device that lost its keys on the server in an earlier session (of an app that did not
/// look, or got no answer): it is mended at the next start, without a login.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_that_lost_its_keys_earlier_is_mended_at_a_start_without_a_login() {
    on_stage("earlier", Tokens::AsGiven, lost_its_keys_earlier).await;
}

async fn lost_its_keys_earlier(stage: &mut Stage) {
    let device = stage.device();
    assert_eq!(stage.bob_to_ann("before").await, Shown::Read, "before");
    stage.forget_device(Way::KeptHere, &device).await;
    let (asked_again, _) = stage.end_of_session().await;
    assert!(asked_again);
    let silent = Fault::Stall { after_head: false };
    stage.proxy.add(on_own_look(silent));
    stage.own_keys.clear();
    stage.log_in_again(asked_again).await;
    assert_eq!(stage.device(), device);
    stage.syncs(6).await;
    let broken = stage.on_server(&device).await;
    println!("== without the mend: {broken:?}");
    // (With Tuwunel its own keys, with Continuwuity those to begin with.)
    assert_ne!(broken, ALL_THERE, "it is broken");
    let _ = stage.known_to_bob(&device).await;
    stage.new_key().await;
    let meanwhile = stage.bob_writes("meanwhile").await;
    let shown = stage.ann_shows(&meanwhile, "meanwhile").await;
    // (Without an answer nothing is said.)
    assert_eq!(stage.own_keys, [OwnKeys::There]);

    stage.stop().await;
    stage.proxy.clear();
    stage.proxy.add(no_keys_at_the_next_look());
    let logins = stage.proxy.seen("/login").len();
    (stage.ann, stage.events) = app(&stage.root.0);
    stage.caught_up().await;
    stage.syncs(6).await;
    assert_eq!(stage.proxy.seen("/login").len(), logins, "no login");
    assert_eq!(stage.own_keys.last(), Some(&OwnKeys::SentAgain));
    assert_eq!(stage.on_server(&device).await, ALL_THERE);
    assert_eq!(stage.known_to_bob(&device).await, Some(true));
    stage.new_key().await;
    assert_eq!(stage.bob_to_ann("after").await, Shown::Read);
    assert!(stage.ann_to_bob("ann after").await.is_some());
    // As the app says: what was written meanwhile stays locked. (With Continuwuity bob had the
    // device's keys all along, and what he had begun with it goes on.)
    println!("== meanwhile: {shown:?}");
    if !broken.keys {
        assert_ne!(shown, Shown::Read);
        let now = stage.ann_shows(&meanwhile, "meanwhile").await;
        assert!(matches!(now, Shown::Locked(_)), "{now:?}");
    }
}

/// A device that was signed out and not logged in again stays away: a start on it sends no
/// keys.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_that_was_signed_out_does_not_come_back_without_a_login() {
    on_stage("away", Tokens::AsGiven, signed_out_and_started).await;
}

async fn signed_out_and_started(stage: &mut Stage) {
    let device = stage.device();
    let there = stage.on_server(&device).await;
    assert_eq!(there, ALL_THERE);
    stage.forget_device(Way::KeptHere, &device).await;
    let (asked_again, _) = stage.end_of_session().await;
    assert!(asked_again);
    stage.stop().await;
    let uploads = stage.proxy.seen("/keys/upload").len();
    (stage.ann, stage.events) = app(&stage.root.0);
    let _ = stage.end_of_session().await;
    // Whatever were still under way has arrived by then.
    stage.next(Duration::from_secs(5), |_| false).await;
    assert_eq!(stage.proxy.seen("/keys/upload").len(), uploads);
    let now = stage.on_server(&device).await;
    assert!(!now.keys && !now.to_begin, "{now:?}");
}
