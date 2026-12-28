//! With the real worker, at a stand-in for a server with the sliding sync.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use futures::future::join_all;

use super::*;
use crate::matrix::agent::AgentCmd;
use crate::matrix::rooms::tests::timeline_where;
use crate::matrix::verify::tests::{wait_for, worker_paths};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, SyncStatus,
    WorkerOptions, spawn_with,
};
use crate::model::{Message, SendState};

mod back;

/// What the server does, by turns.
struct Turns {
    /// Bob came: its next answer tells of him.
    came: AtomicBool,
    /// It takes no messages, for now.
    refuses: AtomicBool,
    /// It takes no messages, and says so for good.
    forbids: AtomicBool,
    /// Its sync has no answers either.
    down: AtomicBool,
    /// Its answers of the sync are on their way until `way` has a permit.
    slow: AtomicBool,
    way: Arc<Semaphore>,
    /// Its lists of members take a moment, as at any real server.
    late_lists: AtomicBool,
    /// What it says when it is asked who has which devices.
    devices: Mutex<Devices>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Devices {
    /// Nobody has one.
    #[default]
    None,
    /// That it is too busy.
    Busy,
    /// That it will not say.
    Refused,
    /// Nothing at all.
    Silence,
}

impl Default for Turns {
    fn default() -> Self {
        Self {
            came: AtomicBool::new(false),
            refuses: AtomicBool::new(false),
            forbids: AtomicBool::new(false),
            down: AtomicBool::new(false),
            slow: AtomicBool::new(false),
            way: Arc::new(Semaphore::new(0)),
            late_lists: AtomicBool::new(false),
            devices: Mutex::default(),
        }
    }
}

/// How a server tells that bob came.
#[derive(Clone, Copy, PartialEq)]
enum Tells {
    InTheTimeline,
    InTheStateToo,
    /// Not at all: the answer that did is lost.
    ByTheCountAlone,
}

struct Stage {
    server: fake::Server,
    turns: Arc<Turns>,
    root: PathBuf,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn app(root: &Path) -> (MatrixHandle, MatrixEventRx) {
    // Never, as far as these tests go: what goes out does so because the list came.
    app_with(root, Duration::from_secs(600))
}

fn app_with(root: &Path, list_patience: Duration) -> (MatrixHandle, MatrixEventRx) {
    let usual = WorkerOptions::agent(SecretStoreMode::File);
    app_that_pauses(root, list_patience, usual.send_retry_pauses)
}

/// It tries what has failed again after these `pauses`.
fn app_that_pauses(
    root: &Path,
    list_patience: Duration,
    pauses: &'static [Duration],
) -> (MatrixHandle, MatrixEventRx) {
    let options = WorkerOptions {
        list_patience,
        send_retry_pauses: pauses,
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    spawn_with(worker_paths(root, "late"), options)
}

async fn stop(handle: MatrixHandle, mut events: MatrixEventRx) {
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

async fn caught_up(events: &mut MatrixEventRx) {
    wait_for(events, "the first answer", |e| {
        matches!(e, MatrixEvent::CaughtUp)
    })
    .await;
}

fn is_message(request: &fake::Request) -> bool {
    request.path.contains("/send/m.room.encrypted/")
}

fn is_for_the_list(request: &fake::Request) -> bool {
    request.path.ends_with("/members")
}

fn write(handle: &MatrixHandle) {
    write_this(handle, "hello");
}

fn write_this(handle: &MatrixHandle, text: &str) {
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: ROOM.to_owned(),
        message: crate::format::parse(text),
        reply_to: None,
    });
}

impl Stage {
    async fn new(name: &str, tells: Tells) -> Self {
        let turns = Arc::new(Turns::default());
        let now = turns.clone();
        let sync = fake::syncing(move |at| {
            let bob = member_event(BOB, "join");
            match at {
                0 => Some(json!({ ROOM: {
                    "initial": true,
                    "name": "Late",
                    "joined_count": if now.came.load(Ordering::SeqCst) { 2 } else { 1 },
                    "invited_count": 0,
                    "timeline": [],
                    "required_state": [
                        fake::state("m.room.create", "", json!({ "room_version": "10" })),
                        fake::state(
                            "m.room.encryption",
                            "",
                            json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
                        ),
                        member_event(fake::ME, "join"),
                    ],
                } })),
                1 if now.came.load(Ordering::SeqCst) => {
                    let (timeline, state) = match tells {
                        Tells::InTheTimeline => (vec![bob], vec![]),
                        Tells::InTheStateToo => (vec![bob.clone()], vec![bob]),
                        Tells::ByTheCountAlone => (vec![], vec![]),
                    };
                    // (A count that tells of bob would do without the timeline.)
                    let counted = if tells == Tells::InTheTimeline { 1 } else { 2 };
                    Some(json!({ ROOM: {
                        "joined_count": counted,
                        "timeline": timeline,
                        "required_state": state,
                    } }))
                }
                _ => None,
            }
        });
        let now = turns.clone();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/members") {
                    let mut people = vec![(fake::ME, "join")];
                    if now.came.load(Ordering::SeqCst) {
                        people.push((BOB, "join"));
                    }
                    return Some(if now.late_lists.load(Ordering::SeqCst) {
                        fake::Reply::Late(list(&people))
                    } else {
                        fake::Reply::Json(list(&people))
                    });
                }
                let devices = *now.devices.lock().unwrap();
                if request.path.ends_with("/keys/query") && devices != Devices::None {
                    let no = json!({ "errcode": "M_UNKNOWN", "error": "no" }).to_string();
                    return Some(match devices {
                        Devices::Busy => fake::Reply::Status(503, no),
                        Devices::Refused => fake::Reply::Status(400, no),
                        Devices::None | Devices::Silence => fake::Reply::Never,
                    });
                }
                if request.path.ends_with("/keys/query") {
                    // Nobody has a device. (Whoever the answer leaves out, or came while the
                    // sync is down, has the SDK wait 5 s for one before each message.)
                    let mut asked: Value = serde_json::from_str(&request.body).unwrap();
                    for (_, devices) in asked["device_keys"].as_object_mut().unwrap() {
                        *devices = json!({});
                    }
                    let nobody = json!({ "device_keys": asked["device_keys"] });
                    return Some(fake::Reply::Json(nobody.to_string()));
                }
                if request.path.contains("/event/") {
                    let old = json!({
                        "type": "m.room.message",
                        "event_id": "$old:localhost",
                        "room_id": ROOM,
                        "sender": fake::ME,
                        "origin_server_ts": 1,
                        "content": { "msgtype": "m.text", "body": "older" },
                    });
                    return Some(fake::Reply::Json(old.to_string()));
                }
                if request.method == "PUT"
                    && request.path.contains("/send/")
                    && now.forbids.load(Ordering::SeqCst)
                {
                    let no = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
                    return Some(fake::Reply::Status(403, no.to_string()));
                }
                if request.method == "PUT" && request.path.contains("/send/") {
                    return Some(if now.refuses.load(Ordering::SeqCst) {
                        let busy = json!({ "errcode": "M_UNKNOWN", "error": "busy" });
                        fake::Reply::Status(503, busy.to_string())
                    } else {
                        fake::Reply::Json(json!({ "event_id": "$sent" }).to_string())
                    });
                }
                let answer = sync(request);
                if !request.path.ends_with("simplified_msc3575/sync") {
                    return answer;
                }
                if now.down.load(Ordering::SeqCst) {
                    let down = json!({ "errcode": "M_UNKNOWN", "error": "down" });
                    return Some(fake::Reply::Status(502, down.to_string()));
                }
                match answer {
                    Some(fake::Reply::Json(body) | fake::Reply::Late(body))
                        if now.slow.load(Ordering::SeqCst) =>
                    {
                        Some(fake::Reply::Held(now.way.clone(), body))
                    }
                    answer => answer,
                }
            }),
        )
        .await;
        let root = std::env::temp_dir().join(format!("mr-late-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Self {
            server,
            turns,
            root,
        }
    }

    /// The app with the room open and its list of members fetched, from before bob came.
    async fn with_the_room_open(&self) -> (MatrixHandle, MatrixEventRx) {
        self.opens_the_room(app(&self.root)).await
    }

    async fn opens_the_room(
        &self,
        (handle, mut events): (MatrixHandle, MatrixEventRx),
    ) -> (MatrixHandle, MatrixEventRx) {
        self.log_in(&handle, &mut events, 1).await;
        self.until("the list of members", || lists_asked_for(&self.server) == 1)
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        (handle, events)
    }

    /// Logs in and opens the room.
    async fn log_in(&self, handle: &MatrixHandle, events: &mut MatrixEventRx, generation: u64) {
        handle.send(MatrixCmd::LoginPassword {
            homeserver: self.server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        caught_up(events).await;
        handle.send(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation,
        });
    }

    async fn until(&self, what: &str, there: impl Fn() -> bool) {
        for _ in 0..2000 {
            if there() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Writes until no message has bob's devices asked for. The SDK asks for him beside the
    /// sync: once it has, it does not ask before a message as long as the sync goes on.
    async fn writes_until_nobody_is_asked_for(&self, handle: &MatrixHandle) {
        for _ in 0..20 {
            let from = self.server.requests().len();
            write(handle);
            self.lists_before_the_message(from).await;
            let asked = self.server.requests();
            if !asked[from..].iter().any(is_for_bobs_devices) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        panic!("asked for before each message");
    }

    /// Writes a message that the server does not take for now, so that it waits: the SDK
    /// tries it three times and stops the room's queue.
    async fn write_in_vain(&self, handle: &MatrixHandle) {
        self.turns.refuses.store(true, Ordering::SeqCst);
        let from = self.server.requests().len();
        write(handle);
        self.until("the tries", || {
            let asked = self.server.requests();
            let tries = asked[from..].iter().filter(|request| is_message(request));
            tries.count() >= 3
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    /// The lists asked for from request number `from` on until a message was sent.
    async fn lists_before_the_message(&self, from: usize) -> usize {
        self.until("the message", || {
            self.server.requests()[from..].iter().any(is_message)
        })
        .await;
        let asked = self.server.requests();
        let until = asked[from..].iter().position(is_message).unwrap();
        asked[from..from + until]
            .iter()
            .filter(|request| is_for_the_list(request))
            .count()
    }
}

/// With a server that tells of who came in the timeline alone the list is asked for again, and
/// where it stands among the state too nothing is asked that was not asked before.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_message_goes_to_who_came_however_the_server_tells_it() {
    let cases = [
        ("timeline", Tells::InTheTimeline, 1),
        ("state", Tells::InTheStateToo, 0),
        ("count", Tells::ByTheCountAlone, 1),
    ];
    let runs = cases.map(async |(name, tells, lists)| {
        let stage = Stage::new(name, tells).await;
        let (handle, events) = stage.with_the_room_open().await;
        stage.turns.came.store(true, Ordering::SeqCst);
        // The answer that tells of bob is taken in once the next is asked for.
        stage
            .until("the news", || {
                let asked = stage.server.requests();
                asked.iter().any(|request| request.query.contains("pos=2"))
            })
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let from = stage.server.requests().len();
        write(&handle);
        assert_eq!(stage.lists_before_the_message(from).await, lists, "{name}");
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// Bob came while the app was closed, and only the server's count tells of it: whatever is
/// sent first after the start goes to him too, however soon.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_message_after_a_start_goes_to_who_came_before_it() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum First {
        /// What waited from before, with the room never opened.
        Waited,
        /// An agent's, which opens no room and has no queue.
        Agent,
        /// Nor has a forwarded one.
        Forwarded,
        Written,
    }
    let cases = [
        (First::Waited, true),
        (First::Agent, false),
        (First::Agent, true),
        (First::Forwarded, false),
        (First::Forwarded, true),
        (First::Written, false),
        (First::Written, true),
    ];
    let runs = cases.map(async |(first, at_once)| {
        let stage = Stage::new(&format!("{first:?}-{at_once}"), Tells::ByTheCountAlone).await;
        let (handle, events) = stage.with_the_room_open().await;
        if first == First::Waited {
            stage.write_in_vain(&handle).await;
        }
        stop(handle, events).await;
        stage.turns.came.store(true, Ordering::SeqCst);
        stage.turns.refuses.store(false, Ordering::SeqCst);

        stage.turns.slow.store(at_once, Ordering::SeqCst);
        let from = stage.server.requests().len();
        let (handle, mut events) = app(&stage.root);
        if at_once {
            wait_for(&mut events, "the session", |e| {
                matches!(e, MatrixEvent::LoggedIn { .. })
            })
            .await;
        } else {
            caught_up(&mut events).await;
        }
        match first {
            First::Waited => {}
            First::Agent => handle.send(MatrixCmd::Agent(AgentCmd::Send {
                request: 1,
                room_id: ROOM.to_owned(),
                text: "hello".to_owned(),
                key: None,
            })),
            First::Forwarded => handle.send(MatrixCmd::Forward {
                from_room_id: ROOM.to_owned(),
                event_id: "$old:localhost".to_owned(),
                to_room_id: ROOM.to_owned(),
                number: None,
            }),
            First::Written => write(&handle),
        }
        if at_once {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Nor is the list asked for: it may well be whole.
            let asked = stage.server.requests();
            let early = |request| is_message(request) || is_for_the_list(request);
            assert!(!asked[from..].iter().any(early), "{first:?}");
            stage.turns.slow.store(false, Ordering::SeqCst);
            stage.turns.way.add_permits(100);
        }
        let lists = stage.lists_before_the_message(from).await;
        assert_eq!(lists, 1, "{first:?}, at once: {at_once}");
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// A message that failed for good before the app was closed is tried again by the user as soon
/// as it is on the screen: it waits for the room list like any other, and goes to bob too, who
/// came meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_tried_again_right_after_a_start_goes_to_who_came_before_it() {
    let failed = |messages: &[Message]| messages.iter().any(|m| m.state == SendState::Failed);
    let stage = Stage::new("retried", Tells::ByTheCountAlone).await;
    let (handle, mut events) = stage.with_the_room_open().await;
    stage.turns.forbids.store(true, Ordering::SeqCst);
    write(&handle);
    timeline_where(&mut events, ROOM, 1, failed).await;
    stop(handle, events).await;
    stage.turns.came.store(true, Ordering::SeqCst);
    stage.turns.forbids.store(false, Ordering::SeqCst);

    stage.turns.slow.store(true, Ordering::SeqCst);
    let from = stage.server.requests().len();
    let (handle, mut events) = app(&stage.root);
    handle.send(MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 2,
    });
    let messages = timeline_where(&mut events, ROOM, 2, failed).await;
    let message = messages.iter().find(|m| m.state == SendState::Failed);
    handle.send(MatrixCmd::Retry {
        room_id: ROOM.to_owned(),
        item: message.unwrap().item.clone().unwrap(),
    });
    // It is on its way, for all that the user sees.
    timeline_where(&mut events, ROOM, 2, |messages| {
        messages.iter().any(|m| m.state == SendState::Sending)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let asked = stage.server.requests();
    let early = |request| is_message(request) || is_for_the_list(request);
    assert!(!asked[from..].iter().any(early));
    stage.turns.slow.store(false, Ordering::SeqCst);
    stage.turns.way.add_permits(100);
    assert_eq!(stage.lists_before_the_message(from).await, 1);
    stop(handle, events).await;
}

/// A server that takes messages and has no answer to the sync. Who came since the list was
/// fetched is not known then, so it is asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_goes_out_without_the_room_list_after_a_while() {
    let stage = Stage::new("patience", Tells::ByTheCountAlone).await;
    let (handle, events) = stage.with_the_room_open().await;
    stop(handle, events).await;
    stage.turns.slow.store(true, Ordering::SeqCst);
    let from = stage.server.requests().len();
    let (handle, events) = app_with(&stage.root, Duration::from_secs(1));
    write(&handle);
    assert_eq!(stage.lists_before_the_message(from).await, 1);
    stop(handle, events).await;
}

/// The sync is down for a while, and messages go through. The first in the room has the list
/// asked for, as somebody may have come, and the next does not. The same when the sync is down
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_while_the_sync_is_down_has_the_list_asked_for_once() {
    let stage = Stage::new("down", Tells::InTheTimeline).await;
    let (handle, mut events) = stage.with_the_room_open().await;
    for lists in [[1, 0], [1, 0]] {
        stage.turns.down.store(true, Ordering::SeqCst);
        wait_for(&mut events, "the failure", |e| {
            matches!(e, MatrixEvent::SyncTrouble(_))
        })
        .await;
        for lists in lists {
            let from = stage.server.requests().len();
            write(&handle);
            assert_eq!(stage.lists_before_the_message(from).await, lists);
        }
        stage.turns.down.store(false, Ordering::SeqCst);
        wait_for(&mut events, "the sync to be back", |e| {
            matches!(e, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    stop(handle, events).await;
}

/// The network is back, and the sync is started anew: what is written until the room list is up to
/// date waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_while_the_sync_starts_anew_waits_for_the_room_list() {
    let stage = Stage::new("anew", Tells::ByTheCountAlone).await;
    let (handle, events) = stage.with_the_room_open().await;
    // Once one went out, the queues are on.
    write(&handle);
    assert_eq!(stage.lists_before_the_message(0).await, 1);
    handle.send(MatrixCmd::NetworkGone);
    stage.turns.slow.store(true, Ordering::SeqCst);
    let from = stage.server.requests().len();
    handle.send(MatrixCmd::NudgeSync);
    write(&handle);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!stage.server.requests()[from..].iter().any(is_message));
    stage.turns.slow.store(false, Ordering::SeqCst);
    stage.turns.way.add_permits(100);
    assert_eq!(stage.lists_before_the_message(from).await, 0);
    stop(handle, events).await;
}

/// The sync is started anew while the first start still waits for the room list: what waits to
/// be sent gives the new one its time.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_waits_is_over_when_the_sync_is_started_anew() {
    const PATIENCE: Duration = Duration::from_secs(4);
    let stage = Stage::new("over", Tells::ByTheCountAlone).await;
    let (handle, events) = stage.with_the_room_open().await;
    stop(handle, events).await;
    stage.turns.slow.store(true, Ordering::SeqCst);
    let from = stage.server.requests().len();
    let (handle, mut events) = app_with(&stage.root, PATIENCE);
    wait_for(&mut events, "the session", |e| {
        matches!(e, MatrixEvent::LoggedIn { .. })
    })
    .await;
    write(&handle);
    tokio::time::sleep(PATIENCE / 2).await;
    handle.send(MatrixCmd::NetworkGone);
    handle.send(MatrixCmd::NudgeSync);
    tokio::time::sleep(PATIENCE * 3 / 4).await;
    assert!(!stage.server.requests()[from..].iter().any(is_message));
    assert_eq!(stage.lists_before_the_message(from).await, 1);
    stop(handle, events).await;
}

fn is_for_bobs_devices(request: &fake::Request) -> bool {
    request.path.ends_with("/keys/query") && request.body.contains(BOB)
}

/// Bob came while there was no connection, or while the page was frozen, and a message had
/// been waiting since before that.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_for_the_connection_goes_to_who_came_meanwhile() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Back {
        /// The page goes on.
        Resumed,
        /// The network is said to be back.
        Nudged,
        /// The sync is tried again.
        ByItself,
    }
    let runs = [Back::Resumed, Back::Nudged, Back::ByItself].map(async |back| {
        let stage = Stage::new(&format!("{back:?}"), Tells::ByTheCountAlone).await;
        let (handle, mut events) = stage.with_the_room_open().await;
        stage.write_in_vain(&handle).await;
        if back == Back::Resumed {
            handle.send(MatrixCmd::PauseSync);
        } else {
            stage.turns.down.store(true, Ordering::SeqCst);
            wait_for(&mut events, "the failure", |e| {
                matches!(e, MatrixEvent::SyncTrouble(_))
            })
            .await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        stage.turns.came.store(true, Ordering::SeqCst);
        stage.turns.refuses.store(false, Ordering::SeqCst);
        stage.turns.down.store(false, Ordering::SeqCst);

        let from = stage.server.requests().len();
        match back {
            Back::Resumed => handle.send(MatrixCmd::ResumeSync),
            Back::Nudged => handle.send(MatrixCmd::NudgeSync),
            Back::ByItself => {}
        }
        assert_eq!(stage.lists_before_the_message(from).await, 1, "{back:?}");
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// Bob has been in the room all along. He may have logged in on a new device while there was no
/// connection or while the page was frozen, and the server does not say so when it is back: his
/// devices are asked for before the message that waited since then.
#[tokio::test(flavor = "multi_thread")]
async fn devices_are_asked_for_before_what_waited_in_an_outage() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Back {
        Resumed,
        Nudged,
        ByItself,
        /// The sync went on all the time: only the message is tried again.
        Tried,
    }
    let runs = [Back::Resumed, Back::Nudged, Back::ByItself, Back::Tried].map(async |back| {
        let stage = Stage::new(&format!("devices-{back:?}"), Tells::ByTheCountAlone).await;
        stage.turns.came.store(true, Ordering::SeqCst);
        // (Had the SDK the list before it knows that the room is encrypted, it would not follow
        // bob, and ask for him before each message.)
        stage.turns.late_lists.store(true, Ordering::SeqCst);
        let (handle, mut events) = stage.with_the_room_open().await;
        stage.writes_until_nobody_is_asked_for(&handle).await;

        stage.write_in_vain(&handle).await;
        match back {
            Back::Resumed => handle.send(MatrixCmd::PauseSync),
            Back::Nudged | Back::ByItself => {
                stage.turns.down.store(true, Ordering::SeqCst);
                wait_for(&mut events, "the failure", |e| {
                    matches!(e, MatrixEvent::SyncTrouble(_))
                })
                .await;
            }
            Back::Tried => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        stage.turns.refuses.store(false, Ordering::SeqCst);
        let from = stage.server.requests().len();
        stage.turns.down.store(false, Ordering::SeqCst);
        match back {
            Back::Resumed => handle.send(MatrixCmd::ResumeSync),
            Back::Nudged => handle.send(MatrixCmd::NudgeSync),
            Back::ByItself | Back::Tried => {}
        }
        stage.lists_before_the_message(from).await;
        let asked = stage.server.requests();
        let message = from + asked[from..].iter().position(is_message).unwrap();
        assert!(
            asked[from..message].iter().any(is_for_bobs_devices),
            "{back:?}"
        );
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// Two messages wait, and nobody says who has which devices. They go out all the same, each once
/// and in their order, whatever comes meanwhile, and not during a pause.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_goes_out_once_whatever_becomes_of_the_question_about_devices() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Meanwhile {
        Nothing,
        Pause,
        Fence,
        /// The fence is gone again before the session loop saw it.
        FenceUnseen,
        GoneAgain,
        AppClosed,
    }
    let cases = [
        (Devices::Busy, Meanwhile::Nothing),
        (Devices::Refused, Meanwhile::Nothing),
        (Devices::Silence, Meanwhile::Nothing),
        (Devices::Silence, Meanwhile::Pause),
        (Devices::Silence, Meanwhile::Fence),
        (Devices::Silence, Meanwhile::FenceUnseen),
        (Devices::Silence, Meanwhile::GoneAgain),
        (Devices::Silence, Meanwhile::AppClosed),
    ];
    let runs = cases.map(async |(says, meanwhile)| {
        let name = format!("no-devices-{says:?}-{meanwhile:?}");
        let stage = Stage::new(&name, Tells::ByTheCountAlone).await;
        stage.turns.came.store(true, Ordering::SeqCst);
        stage.turns.late_lists.store(true, Ordering::SeqCst);
        let (mut handle, mut events) = stage.with_the_room_open().await;
        stage.writes_until_nobody_is_asked_for(&handle).await;

        stage.write_in_vain(&handle).await;
        while events.try_recv().is_ok() {}
        write_this(&handle, &"long ".repeat(500));
        wait_for(&mut events, "the second to be queued", |e| {
            matches!(e, MatrixEvent::TextQueued(_))
        })
        .await;
        handle.send(MatrixCmd::PauseSync);
        tokio::time::sleep(Duration::from_millis(500)).await;
        *stage.turns.devices.lock().unwrap() = says;
        stage.turns.refuses.store(false, Ordering::SeqCst);
        let from = AtomicUsize::new(stage.server.requests().len());
        let since = |what: fn(&fake::Request) -> bool| -> Vec<usize> {
            let asked = stage.server.requests();
            let asked = asked[from.load(Ordering::SeqCst)..].iter();
            let asked = asked.filter(|request| what(request));
            asked.map(|request| request.body.len()).collect()
        };
        handle.send(MatrixCmd::ResumeSync);
        stage
            .until("the question", || !since(is_for_bobs_devices).is_empty())
            .await;

        // Longer than a question is waited for.
        let long = crate::matrix::late_devices::ANSWER + Duration::from_secs(1);
        match meanwhile {
            Meanwhile::Nothing => {}
            Meanwhile::Pause => {
                handle.send(MatrixCmd::PauseSync);
                tokio::time::sleep(long).await;
                assert_eq!(since(is_message).len(), 0, "{name}");
                handle.send(MatrixCmd::ResumeSync);
            }
            Meanwhile::Fence => {
                handle.arm_write_fence();
                tokio::time::sleep(long).await;
                assert_eq!(since(is_message).len(), 0, "{name}");
                handle.disarm_write_fence();
                handle.send(MatrixCmd::ResumeSync);
            }
            Meanwhile::FenceUnseen => {
                handle.arm_write_fence();
                handle.disarm_write_fence();
                handle.send(MatrixCmd::ResumeSync);
            }
            Meanwhile::GoneAgain => {
                stage.turns.down.store(true, Ordering::SeqCst);
                stage.turns.refuses.store(true, Ordering::SeqCst);
                tokio::time::sleep(long).await;
                stage.turns.down.store(false, Ordering::SeqCst);
                from.store(stage.server.requests().len(), Ordering::SeqCst);
                stage.turns.refuses.store(false, Ordering::SeqCst);
                handle.send(MatrixCmd::NudgeSync);
            }
            Meanwhile::AppClosed => {
                stop(handle, events).await;
                // (After a start the SDK asks for everybody itself, and that wait is its own.)
                *stage.turns.devices.lock().unwrap() = Devices::None;
                (handle, events) = app(&stage.root);
            }
        }
        stage.until(&name, || since(is_message).len() >= 2).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let gone = since(is_message);
        assert!(gone.len() == 2 && gone[0] < gone[1], "{name}: {gone:?}");
        stop(handle, events).await;
    });
    join_all(runs).await;
}
