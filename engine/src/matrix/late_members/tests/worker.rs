//! With the real worker, at a stand-in for a server with the sliding sync.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use futures::future::join_all;

use super::*;
use crate::matrix::agent::AgentCmd;
use crate::matrix::verify::tests::{wait_for, worker_paths};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, WorkerOptions, spawn_with,
};

/// What the server does, by turns.
struct Turns {
    /// Bob came: its next answer tells of him.
    came: AtomicBool,
    /// It takes no messages.
    refuses: AtomicBool,
    /// Its sync has no answers either.
    down: AtomicBool,
    /// Its answers of the sync are on their way until `way` has a permit.
    slow: AtomicBool,
    way: Arc<Semaphore>,
}

impl Default for Turns {
    fn default() -> Self {
        Self {
            came: AtomicBool::new(false),
            refuses: AtomicBool::new(false),
            down: AtomicBool::new(false),
            slow: AtomicBool::new(false),
            way: Arc::new(Semaphore::new(0)),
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
    let options = WorkerOptions {
        list_patience,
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

fn write(handle: &MatrixHandle) {
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: ROOM.to_owned(),
        message: crate::format::parse("hello"),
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
                    Some(json!({ ROOM: {
                        "joined_count": 2,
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
                    return Some(fake::Reply::Json(list(&people)));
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
        let (handle, mut events) = app(&self.root);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: self.server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        caught_up(&mut events).await;
        handle.send(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        });
        self.until("the list of members", || lists_asked_for(&self.server) == 1)
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        (handle, events)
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

    /// Writes a message that the server does not take for now, so that it waits: the SDK
    /// tries it three times and stops the room's queue.
    async fn write_in_vain(&self, handle: &MatrixHandle) {
        self.turns.refuses.store(true, Ordering::SeqCst);
        write(handle);
        self.until("the tries", || {
            let asked = self.server.requests();
            let tries = asked.iter().filter(|request| is_message(request));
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
            .filter(|request| request.path.ends_with("/members"))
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
            })),
            First::Forwarded => handle.send(MatrixCmd::Forward {
                from_room_id: ROOM.to_owned(),
                event_id: "$old:localhost".to_owned(),
                to_room_id: ROOM.to_owned(),
            }),
            First::Written => write(&handle),
        }
        if at_once {
            tokio::time::sleep(Duration::from_secs(1)).await;
            stage.turns.slow.store(false, Ordering::SeqCst);
            stage.turns.way.add_permits(100);
        }
        let lists = stage.lists_before_the_message(from).await;
        assert_eq!(lists, 1, "{first:?}, at once: {at_once}");
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// A server that takes messages and has no answer to the sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_goes_out_without_the_room_list_after_a_while() {
    let stage = Stage::new("patience", Tells::ByTheCountAlone).await;
    let (handle, events) = stage.with_the_room_open().await;
    stop(handle, events).await;
    stage.turns.slow.store(true, Ordering::SeqCst);
    let from = stage.server.requests().len();
    let (handle, events) = app_with(&stage.root, Duration::from_secs(1));
    write(&handle);
    assert_eq!(stage.lists_before_the_message(from).await, 0);
    stop(handle, events).await;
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
