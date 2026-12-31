//! The whole worker at a played server: that what is written goes, once and in order, whatever the
//! session loop and the owner have to tell each other at that moment. The rooms here are not encrypted.
//! Who is asked for before a message goes is tried in `late_members`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::stage::{LONG, QUIET};
use crate::files::Source;
use crate::matrix::rooms::tests::timeline_where;
use crate::matrix::spaces::fake;
use crate::matrix::testing::{wait_for, worker_paths};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, OutgoingFile, Queued, SecretStoreMode,
    WorkerOptions, spawn_with, test_folder,
};
use crate::model::SendState;
use crate::picture_metadata::Metadata;

const HERE: &str = "!here:localhost";
const THERE: &str = "!there:localhost";

/// How long a message that failed waits in some of these tests.
const PAUSE: Duration = Duration::from_secs(2);
static PAUSES: [Duration; 1] = [PAUSE];

/// What the server does from now on.
#[derive(Default)]
struct Turns {
    /// It takes no message, for now.
    busy: AtomicBool,
    /// It takes its time to say that it has a message.
    slow: AtomicBool,
    /// Its sync has no answer any more.
    silent: AtomicBool,
    /// The user has left [`HERE`], from another client.
    left: AtomicBool,
    /// And has joined it again.
    back: AtomicBool,
    /// The last answer of its sync is one from before the user joined [`HERE`]. Asked where they are, it
    /// says so only by permission ([`Stage::may_say`]).
    invited: AtomicBool,
    /// Asked how big a file may be, it says so only by permission, too.
    limits: AtomicBool,
    syncs: AtomicUsize,
    sent: AtomicUsize,
}

struct Stage {
    server: fake::Server,
    turns: Arc<Turns>,
    may_say: Arc<Semaphore>,
    root: PathBuf,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn membership(is: &str) -> Value {
    fake::state("m.room.member", fake::ME, json!({ "membership": is }))
}

fn room() -> Value {
    json!({
        "initial": true,
        "joined_count": 1,
        "invited_count": 0,
        "timeline": [],
        "required_state": [
            fake::state("m.room.create", "", json!({ "room_version": "10" })),
            membership("join"),
        ],
    })
}

fn is_message(request: &fake::Request) -> bool {
    request.method == "PUT" && request.path.contains("/send/m.room.message/")
}

fn words_of(message: &fake::Request) -> String {
    let content: Value = serde_json::from_str(&message.body).unwrap();
    content["body"].as_str().unwrap().to_owned()
}

/// Nobody waits for the sync or the list: what goes does so because it was heard of.
fn options() -> WorkerOptions {
    WorkerOptions {
        list_patience: Duration::from_secs(600),
        ..WorkerOptions::agent(SecretStoreMode::File)
    }
}

fn starts(root: &Path, options: WorkerOptions) -> (MatrixHandle, MatrixEventRx) {
    spawn_with(worker_paths(root, "sends"), options)
}

fn write(handle: &MatrixHandle, room: &str, text: &str) {
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: room.to_owned(),
        message: crate::format::parse(text),
        reply_to: None,
    });
}

async fn is_caught_up(events: &mut MatrixEventRx) {
    wait_for(events, "the first answer", |event| {
        matches!(event, MatrixEvent::CaughtUp)
    })
    .await;
}

fn sends_a_file(handle: &MatrixHandle) {
    let file = OutgoingFile::from(Source::Bytes {
        name: "way.txt".to_owned(),
        mime: "text/plain".to_owned(),
        data: b"to the left"[..].into(),
        video: None,
        small: None,
    });
    handle.send(MatrixCmd::SendFiles {
        send: 1,
        room_id: HERE.to_owned(),
        files: vec![file],
        caption: None,
        reply_to: None,
        metadata: Metadata::Keep,
        noted: Vec::new(),
    });
}

/// Until the worker has ended. What it says meanwhile.
async fn quits(handle: MatrixHandle, mut events: MatrixEventRx) -> Vec<MatrixEvent> {
    handle.send(MatrixCmd::Shutdown);
    let mut said = Vec::new();
    let ends = async {
        while let Some(event) = events.recv().await {
            said.push(event);
        }
    };
    let ended = tokio::time::timeout(LONG, ends).await;
    ended.expect("the worker does not end");
    said
}

impl Stage {
    async fn new(name: &str) -> Self {
        let turns = Arc::new(Turns::default());
        let may_say = Arc::new(Semaphore::new(0));
        let permits = may_say.clone();
        let now = turns.clone();
        let sync = fake::syncing(move |at| match at {
            0 => Some(json!({ HERE: room(), THERE: room() })),
            1 if now.left.load(Ordering::SeqCst) => Some(json!({ HERE: {
                "joined_count": 0,
                "timeline": [membership("leave")],
                "required_state": [membership("leave")],
            } })),
            1 if now.invited.load(Ordering::SeqCst) => {
                now.silent.store(true, Ordering::SeqCst);
                let state = [
                    fake::state("m.room.create", "", json!({ "room_version": "10" })),
                    membership("invite"),
                ];
                Some(json!({ HERE: { "initial": true, "invite_state": state } }))
            }
            2 if now.back.load(Ordering::SeqCst) => Some(json!({ HERE: room() })),
            _ => None,
        });
        let now = turns.clone();
        let answer = move |request: &fake::Request| {
            if request.path.ends_with("simplified_msc3575/sync") {
                now.syncs.fetch_add(1, Ordering::SeqCst);
                if now.silent.load(Ordering::SeqCst) {
                    return Some(fake::Reply::Never);
                }
            }
            if request.method == "GET" && request.path.contains("/state/m.room.encryption") {
                let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                return Some(fake::Reply::Status(404, none.to_string()));
            }
            if request.path.ends_with("/joined_rooms") {
                let rooms = json!({ "joined_rooms": [HERE, THERE] }).to_string();
                return Some(if now.invited.load(Ordering::SeqCst) {
                    fake::Reply::Held(permits.clone(), rooms)
                } else {
                    fake::Reply::Json(rooms)
                });
            }
            if fake::asks_for_the_limit(request) {
                let limit = fake::UPLOADS.to_owned();
                return Some(if now.limits.load(Ordering::SeqCst) {
                    fake::Reply::Held(permits.clone(), limit)
                } else {
                    fake::Reply::Json(limit)
                });
            }
            if request.path.ends_with("/upload") {
                let taken = json!({ "content_uri": "mxc://localhost/uploaded" });
                return Some(fake::Reply::Json(taken.to_string()));
            }
            if is_message(request) {
                if now.busy.load(Ordering::SeqCst) {
                    let busy = json!({ "errcode": "M_UNKNOWN", "error": "busy" });
                    return Some(fake::Reply::Status(503, busy.to_string()));
                }
                let is_away = now.left.load(Ordering::SeqCst) && !now.back.load(Ordering::SeqCst);
                if is_away && request.path.contains(HERE) {
                    let no = json!({ "errcode": "M_FORBIDDEN", "error": "not in the room" });
                    return Some(fake::Reply::Status(403, no.to_string()));
                }
                let n = now.sent.fetch_add(1, Ordering::SeqCst);
                let taken = json!({ "event_id": format!("$sent{n}:localhost") }).to_string();
                return Some(if now.slow.load(Ordering::SeqCst) {
                    fake::Reply::Late(taken)
                } else {
                    fake::Reply::Json(taken)
                });
            }
            sync(request)
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let root = test_folder(&format!("sends-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        Self {
            server,
            turns,
            may_say,
            root,
        }
    }

    fn logs_in(&self, handle: &MatrixHandle) {
        handle.send(MatrixCmd::LoginPassword {
            homeserver: self.server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
    }

    /// Logged in, and the sync has answered.
    async fn is_up(&self, options: WorkerOptions) -> (MatrixHandle, MatrixEventRx) {
        let (handle, mut events) = starts(&self.root, options);
        self.logs_in(&handle);
        is_caught_up(&mut events).await;
        (handle, events)
    }

    /// The words of what the server was sent in `room`, in order, each try.
    fn has(&self, room: &str) -> Vec<String> {
        let requests = self.server.requests();
        let here = |request: &&fake::Request| is_message(request) && request.path.contains(room);
        requests.iter().filter(here).map(words_of).collect()
    }

    /// The same, but each message once: the server knows one that comes again by its number.
    fn was_told(&self, room: &str) -> Vec<String> {
        let mut seen = HashSet::new();
        let requests = self.server.requests();
        let here = |request: &&fake::Request| is_message(request) && request.path.contains(room);
        let once = requests
            .iter()
            .filter(here)
            .filter(|r| seen.insert(&r.path));
        once.map(words_of).collect()
    }

    /// How often it was tried to send something in `room`, when the try that is under way is over.
    async fn tries(&self, room: &str) -> usize {
        loop {
            let tries = self.has(room).len();
            tokio::time::sleep(PAUSE / 2).await;
            if tries == self.has(room).len() {
                return tries;
            }
        }
    }

    async fn until(&self, what: &str, there: impl Fn() -> bool) {
        let since = tokio::time::Instant::now();
        while !there() {
            assert!(since.elapsed() < LONG, "waited in vain for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// The app has taken the file, and nobody is there any more to be told that it was not sent. It goes in
/// this session or in the next one.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_sent_right_before_quitting_goes_out_once() {
    let stage = Stage::new("file").await;
    let (handle, mut events) = stage.is_up(options()).await;
    handle.send(MatrixCmd::OpenRoom {
        room_id: HERE.to_owned(),
        generation: 1,
    });
    timeline_where(&mut events, HERE, 1, |_| true).await;
    sends_a_file(&handle);
    let said = quits(handle, events).await;
    let is_queued = |event: &MatrixEvent| matches!(event, MatrixEvent::FilesSent(1));
    assert!(
        said.iter().any(is_queued),
        "it did not get into the queue: {said:?}"
    );

    let (handle, events) = starts(&stage.root, options());
    stage
        .until("the file", || !stage.has(HERE).is_empty())
        .await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(stage.has(HERE), ["way.txt"]);
    quits(handle, events).await;
}

/// Whoever quits waits a moment for a file that is just made ready. What was written elsewhere goes out
/// meanwhile, and not with the next start.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_written_right_before_quitting_goes_while_a_file_is_made_ready() {
    let stage = Stage::new("quits").await;
    // (The file waits for that.)
    stage.turns.limits.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.is_up(options()).await;
    handle.send(MatrixCmd::OpenRoom {
        room_id: HERE.to_owned(),
        generation: 1,
    });
    timeline_where(&mut events, HERE, 1, |_| true).await;
    sends_a_file(&handle);
    handle.send(MatrixCmd::OpenRoom {
        room_id: THERE.to_owned(),
        generation: 2,
    });
    timeline_where(&mut events, THERE, 2, |_| true).await;
    write(&handle, THERE, "nearly gone");
    let goes_first = async {
        let goes = || stage.has(THERE) == ["nearly gone"];
        tokio::time::timeout(Duration::from_secs(4), stage.until("the message", goes))
            .await
            .expect("it does not go");
        assert!(stage.has(HERE).is_empty());
        stage.may_say.add_permits(9);
    };
    futures::join!(quits(handle, events), goes_first);
}

/// A big profile takes a while from the start of the sync until the loop listens to it, and the first
/// answers come before that. What is written goes with them: the next answer may be half a minute away,
/// and here there is none.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_before_the_loop_listens_lets_the_messages_go() {
    let stage = Stage::new("early").await;
    let (handle, mut events) = starts(
        &stage.root,
        WorkerOptions {
            start_takes: Duration::from_secs(1),
            ..options()
        },
    );
    stage.logs_in(&handle);
    // (There are two syncs, and the room list is up to date with the second answer of its own.)
    let answers = || stage.turns.syncs.load(Ordering::SeqCst) >= 6;
    stage.until("the first answers", answers).await;
    stage.turns.silent.store(true, Ordering::SeqCst);
    wait_for(&mut events, "the session", |event| {
        matches!(event, MatrixEvent::LoggedIn { .. })
    })
    .await;
    write(&handle, HERE, "hello");
    stage
        .until("the message", || !stage.has(HERE).is_empty())
        .await;
    quits(handle, events).await;
}

/// A message to [`HERE`] failed for now, and is to be tried again. Somewhere else the user has left the
/// room meanwhile, and the app has heard of it. The server takes messages again. Says how many tries
/// there were.
async fn a_message_waits_in_a_room_that_was_left(
    name: &str,
) -> (Stage, usize, MatrixHandle, MatrixEventRx) {
    let stage = Stage::new(name).await;
    let (handle, mut events) = stage
        .is_up(WorkerOptions {
            send_retry_pauses: &PAUSES,
            ..options()
        })
        .await;
    handle.send(MatrixCmd::OpenRoom {
        room_id: HERE.to_owned(),
        generation: 1,
    });
    stage.turns.busy.store(true, Ordering::SeqCst);
    write(&handle, HERE, "waits");
    timeline_where(&mut events, HERE, 1, |messages| {
        messages.iter().any(|m| m.state == SendState::Sending)
    })
    .await;
    stage
        .until("the SDK's tries", || stage.has(HERE).len() >= 3)
        .await;
    stage.turns.left.store(true, Ordering::SeqCst);
    wait_for(&mut events, "a list without the room", |event| {
        matches!(event, MatrixEvent::Rooms(rooms) if rooms.iter().all(|room| room.id != HERE))
    })
    .await;
    let tries = stage.tries(HERE).await;
    stage.turns.busy.store(false, Ordering::SeqCst);
    (stage, tries, handle, events)
}

/// Nothing is tried there any more, and the other rooms go on.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_tried_again_in_a_room_that_the_sync_says_was_left() {
    let (stage, tries, handle, events) = a_message_waits_in_a_room_that_was_left("left").await;
    write(&handle, THERE, "hello");
    stage
        .until("the other room", || !stage.has(THERE).is_empty())
        .await;
    tokio::time::sleep(PAUSE * 2).await;
    assert_eq!(stage.has(HERE).len(), tries);
    quits(handle, events).await;
}

/// Nobody writes anything there that would have the room looked at.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_in_a_room_that_was_left_goes_once_the_user_is_in_it_again() {
    let (stage, tries, handle, events) = a_message_waits_in_a_room_that_was_left("back").await;
    stage.turns.back.store(true, Ordering::SeqCst);
    stage
        .until("the message", || stage.has(HERE).len() > tries)
        .await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(stage.has(HERE).len(), tries + 1);
    assert_eq!(stage.was_told(HERE), ["waits"]);
    quits(handle, events).await;
}

/// An answer from before the user joined makes the room look as if they were only invited. The app asks
/// the server where they are, and puts it right by itself: no answer of the sync comes after that one.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_in_a_room_that_looked_like_an_invitation_goes_once_that_is_put_right() {
    let stage = Stage::new("invited").await;
    let (handle, events) = stage
        .is_up(WorkerOptions {
            send_retry_pauses: &PAUSES,
            ..options()
        })
        .await;
    stage.turns.busy.store(true, Ordering::SeqCst);
    write(&handle, HERE, "waits");
    stage
        .until("the SDK's tries", || stage.has(HERE).len() >= 3)
        .await;
    let asked = || {
        let requests = stage.server.requests();
        let asks = |request: &&fake::Request| request.path.ends_with("/joined_rooms");
        requests.iter().filter(asks).count()
    };
    let before = asked();
    stage.turns.invited.store(true, Ordering::SeqCst);
    stage.until("the question", || asked() > before).await;
    let tries = stage.tries(HERE).await;
    stage.turns.busy.store(false, Ordering::SeqCst);
    tokio::time::sleep(PAUSE * 2).await;
    assert_eq!(stage.has(HERE).len(), tries, "they do not seem to be there");
    stage.may_say.add_permits(1);
    stage
        .until("the message", || stage.has(HERE).len() > tries)
        .await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(stage.has(HERE).len(), tries + 1);
    assert_eq!(stage.was_told(HERE), ["waits"]);
    quits(handle, events).await;
}

/// The SDK tells of everything that happens in the queues, and keeps only the last 32 for whoever is
/// not that fast. The owner then looks for itself what waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_burst_that_the_owner_does_not_hear_all_of_goes_out_once_and_in_order() {
    const MESSAGES: usize = 60;
    let stage = Stage::new("burst").await;
    let (handle, events) = stage
        .is_up(WorkerOptions {
            owner_takes: Duration::from_millis(50),
            ..options()
        })
        .await;
    let words: Vec<_> = (0..MESSAGES).map(|n| format!("number {n}")).collect();
    for words in &words {
        for room in [HERE, THERE] {
            write(&handle, room, words);
        }
    }
    stage
        .until("all of them", || {
            [HERE, THERE]
                .iter()
                .all(|room| stage.has(room).len() >= MESSAGES)
        })
        .await;
    tokio::time::sleep(QUIET).await;
    for room in [HERE, THERE] {
        assert_eq!(stage.has(room), words, "{room}");
    }
    quits(handle, events).await;
}

/// Whether it still gets out, has to wait for the next start or comes back into the composer is a
/// matter of milliseconds. But it is one of them, and what comes back does not go as well. The answer
/// of the server is not waited for either: it is sent again at the next start then, as the same message.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_right_before_quitting_goes_out_or_comes_back() {
    let stage = Stage::new("quit").await;
    let (mut handle, mut events) = stage.is_up(options()).await;
    let mut goes = Vec::new();
    let words = ["at once", "a moment later", "on its way"];
    for (word, moment) in words.into_iter().zip([0, 1, 30]) {
        stage.turns.slow.store(true, Ordering::SeqCst);
        write(&handle, HERE, word);
        tokio::time::sleep(Duration::from_millis(moment)).await;
        let said = quits(handle, events).await;
        let comes_back = |event: &MatrixEvent| matches!(event, MatrixEvent::TextNotSent { .. });
        if !said.iter().any(comes_back) {
            goes.push(word);
        }
        stage.turns.slow.store(false, Ordering::SeqCst);
        (handle, events) = starts(&stage.root, options());
        is_caught_up(&mut events).await;
        stage
            .until("the message", || stage.was_told(HERE).len() >= goes.len())
            .await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(stage.was_told(HERE), goes, "written {moment} ms before");
    }
    quits(handle, events).await;
}

/// The queue has the message, and the app ends before it can take the text out of the draft that
/// the store holds of it. (It does so with a command of its own, which never comes here.)
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_was_queued_right_before_the_app_was_killed_is_no_draft_too() {
    let stage = Stage::new("twice").await;
    stage.turns.busy.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.is_up(options()).await;
    handle.send(MatrixCmd::OpenRoom {
        room_id: HERE.to_owned(),
        generation: 1,
    });
    timeline_where(&mut events, HERE, 1, |_| true).await;
    handle.send(MatrixCmd::SaveDraft {
        room_id: HERE.to_owned(),
        text: "hello".to_owned(),
        below_stored: false,
        tell: false,
    });
    write(&handle, HERE, "hello");
    wait_for(&mut events, "its place in the queue", |event| {
        matches!(event, MatrixEvent::TextQueued(1))
    })
    .await;
    quits(handle, events).await;

    let (handle, mut events) = starts(&stage.root, options());
    is_caught_up(&mut events).await;
    handle.send(MatrixCmd::AskQueued {
        request: 7,
        room_id: None,
    });
    let mut waits = None;
    wait_for(&mut events, "what waits", |event| {
        if let MatrixEvent::Queued {
            request: Some(7),
            queued,
            drafts,
        } = event
        {
            waits = Some((*queued, drafts.clone()));
        }
        waits.is_some()
    })
    .await;
    assert_eq!(waits, Some((Queued::Something(1), Vec::new())));
    // It goes, once.
    stage.turns.busy.store(false, Ordering::SeqCst);
    quits(handle, events).await;
    let (handle, events) = starts(&stage.root, options());
    let goes = || stage.was_told(HERE) == ["hello"];
    stage.until("the message", goes).await;
    quits(handle, events).await;
}
