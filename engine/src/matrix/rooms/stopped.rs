//! The session stops while what the user sent is on its way into the send queue. Either the queue
//! has it, and it goes out after the next login or start, or it is back in the composer: never
//! both. The moment in which both happen is one write to the store long, so the test makes the
//! store slow: it works on one thread, which the test holds, and lets go of for one piece of
//! work at a time. So the session can be stopped after each piece there is.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;

use super::tests::{app_in, live_timelines_of, timeline_where};
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::lanes::Limits;
use crate::matrix::spaces::fake;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, SUPERVISOR_CLOSE_MOST, until_answers_given,
};

mod big_file;

const ROOM: &str = "!stopped:localhost";
const WRITTEN: &str = "meet me at eight";
const AFTER_IT: &str = "written after the login";
/// More pieces of work than anything here takes.
const MOST: usize = 200;

/// Holds the thread that works for the store.
pub(super) struct Held {
    /// Dropped or used, it lets go.
    go: mpsc::Sender<()>,
}

/// The next piece of work for the store holds its thread; and when it does so.
fn hold() -> (Held, oneshot::Receiver<()>) {
    let (go, wait) = mpsc::channel();
    let (tell, holds) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _ = tell.send(());
        let _ = wait.recv();
    });
    (Held { go }, holds)
}

impl Held {
    pub(super) async fn begin() -> Self {
        let (held, holds) = hold();
        holds.await.unwrap();
        held
    }

    /// Lets the store do what it was given so far, and everybody go on who waited for that.
    pub(super) async fn one(&mut self) {
        let (next, holds) = hold();
        let _ = self.go.send(());
        holds.await.unwrap();
        *self = next;
        others_go_on().await;
    }

    /// Lets the store go on, until it has done all it was given.
    pub(super) async fn end(self) {
        drop(self);
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        others_go_on().await;
    }
}

/// There is one thread for all but the store: each task is run until it waits.
async fn others_go_on() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

#[derive(Clone, Copy, Debug)]
enum What {
    Text,
    File,
}

/// How the session ends.
#[derive(Clone, Copy, Debug)]
enum End {
    /// The server refuses it: everything stops at once.
    Refused,
    /// The user quits: what is on its way has [`super::ACTIONS_WAIT`].
    Quit,
    /// The worker crashes: nobody can wait for anything, and the app is told of the crash once
    /// all answers are there (`run_worker` sees to that).
    Crash,
}

/// What came of it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Came {
    /// The queue had it before the end: there is no later moment to stop at.
    queued: bool,
    /// It is back in the composer.
    back: bool,
    /// The server got it from the next session.
    sent: bool,
}

/// The server, and the messages it took.
async fn server() -> (fake::Server, Arc<Mutex<Vec<String>>>) {
    let taken = Arc::new(Mutex::new(Vec::new()));
    let log = taken.clone();
    let answer = move |request: &fake::Request| {
        let path = request.path.as_str();
        if request.method == "GET" && path.contains("/state/m.room.encryption") {
            let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
            return Some(fake::Reply::Status(404, none.to_string()));
        }
        if fake::asks_for_the_limit(request) {
            return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
        }
        if path.ends_with("/upload") {
            let kept = json!({ "content_uri": "mxc://localhost/notes" });
            return Some(fake::Reply::Json(kept.to_string()));
        }
        if request.method != "PUT" || !path.contains("/send/") {
            return None;
        }
        let mut log = log.lock().unwrap();
        log.push(request.body.clone());
        let sent = json!({ "event_id": format!("$sent{}:localhost", log.len()) });
        Some(fake::Reply::Json(sent.to_string()))
    };
    let rooms = json!({ "join": { ROOM: fake::joined(false, vec![]) } });
    (
        fake::Server::answering(rooms, Box::new(answer)).await,
        taken,
    )
}

/// The app and the worker's timelines, as something is sent.
struct Stage {
    server: fake::Server,
    taken: Arc<Mutex<Vec<String>>>,
    timelines: super::Timelines,
    events: MatrixEventRx,
    _watches: Watches,
    app: App,
}

type Watches = (
    tokio::sync::watch::Sender<super::IgnoredSet>,
    tokio::sync::watch::Sender<u64>,
);

/// Whether there is something in the composer.
fn holds(app: &App) -> bool {
    !app.composer.text().is_empty() || !app.attachments().is_empty()
}

/// The app hears what the worker says. Whether something is in the send queue, says that.
fn hears(events: &mut MatrixEventRx, app: &mut App) -> bool {
    let mut queued = false;
    while let Ok(event) = events.try_recv() {
        queued |= matches!(
            event,
            MatrixEvent::TextQueued(_) | MatrixEvent::FilesSent(_)
        );
        app.on_matrix(event);
    }
    queued
}

/// The room is open, and nothing is sent. The store is in `root`.
async fn opened(root: &Path, limits: Limits) -> (Stage, UnboundedReceiver<MatrixCmd>) {
    let (server, taken) = server().await;
    let client = fake::client_with_databases(&server, &root.join("stores")).await;
    // As after an outage: what is queued waits, so that it is seen what the queue holds.
    client.send_queue().set_enabled(false).await;
    let (mut timelines, mut events, watches) =
        live_timelines_of(client, &crate::matrix::left::LeftRooms::default());
    timelines.lanes.set_limits(limits);
    let opens = MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 1,
    };
    timelines.handle(opens).await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let (app, asked) = app_in(ROOM);
    let stage = Stage {
        server,
        taken,
        timelines,
        events,
        _watches: watches,
        app,
    };
    (stage, asked)
}

/// `what` is sent, and the store has done nothing for it yet.
async fn sent(what: What, root: &Path, limits: Limits) -> (Stage, Held) {
    let (mut stage, mut asked) = opened(root, limits).await;
    let app = &mut stage.app;
    match what {
        What::Text => {
            for c in WRITTEN.chars() {
                let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
                app.on_event(InputEvent::Key(key));
            }
        }
        What::File => {
            let file = root.join("notes.txt");
            std::fs::write(&file, b"notes").unwrap();
            app.on_event(InputEvent::Paste(file.display().to_string()));
            assert_eq!(app.attachments().len(), 1);
        }
    }
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.on_event(InputEvent::Key(enter));
    assert!(!holds(&stage.app), "it is out");

    let store = Held::begin().await;
    while let Ok(command) = asked.try_recv() {
        if matches!(
            command,
            MatrixCmd::Send { .. } | MatrixCmd::SendFiles { .. }
        ) {
            stage.timelines.handle_in_session(command).await;
        }
    }
    others_go_on().await;
    (stage, store)
}

/// `what` is sent, and the session ends after `pieces` pieces of work of the store.
async fn stopped_after(pieces: usize, what: What, end: End, root: &Path) -> Came {
    let (mut stage, mut store) = sent(what, root, Limits::default()).await;
    for _ in 0..pieces {
        store.one().await;
    }
    let queued = hears(&mut stage.events, &mut stage.app);
    if matches!(end, End::Quit) {
        let wait = Duration::from_secs(1);
        stage.timelines.finish_uploads(wait).await;
    }
    // The store does what it was given, whoever waits for it, and goes on with the end.
    let goes_on = async {
        others_go_on().await;
        store.end().await;
    };
    if matches!(end, End::Crash) {
        stage.app.on_matrix(MatrixEvent::WorkerCrashing);
        let answers = stage.timelines.events.clone();
        drop(stage.timelines);
        let answered = until_answers_given(&answers);
        let answered = tokio::time::timeout(SUPERVISOR_CLOSE_MOST, answered);
        let (answered, ()) = futures::join!(answered, goes_on);
        answered.expect("all that was sent is answered");
    } else {
        futures::join!(stage.timelines.stop(), goes_on);
    }
    others_go_on().await;
    hears(&mut stage.events, &mut stage.app);
    if matches!(end, End::Crash) {
        stage.app.on_worker_crashed(true);
    }
    let back = holds(&stage.app);
    let next = fake::client_with_databases(&stage.server, &root.join("stores")).await;
    let went = went_after(next, &stage.taken).await;
    let sent = went.iter().any(|body| match what {
        What::Text => body.contains(WRITTEN),
        What::File => body.contains("notes.txt"),
    });
    Came { queued, back, sent }
}

/// What the server has taken in the end, also from the next session, `client`.
async fn went_after(client: Client, taken: &Mutex<Vec<String>>) -> Vec<String> {
    client.send_queue().set_enabled(true).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    let last = RoomMessageEventContent::text_plain(AFTER_IT);
    room.send_queue().send(last.into()).await.unwrap();
    // The room's messages go out in their order: what waited is there before this one.
    let there = async {
        let is_last = |body: &String| body.contains(AFTER_IT);
        while !taken.lock().unwrap().iter().any(is_last) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let there = tokio::time::timeout(Duration::from_secs(20), there).await;
    there.expect("the next session sends");
    taken.lock().unwrap().clone()
}

/// Runs `future` with one thread for the store and one for everything else.
pub(super) fn with_a_slow_store<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(future)
}

/// A folder of its own for the stores.
fn folder(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("mr-stopped-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

/// Stops the session after each piece of work there is, and says after which of them `what` was
/// not where it should be: in one place.
fn wrong_after(what: What, end: End) -> Vec<(usize, Came)> {
    let mut wrong = Vec::new();
    for pieces in 0..MOST {
        let root = folder(&format!("{what:?}-{end:?}"));
        let came = with_a_slow_store(stopped_after(pieces, what, end, &root));
        if came.back == came.sent {
            wrong.push((pieces, came));
        }
        if came.queued {
            let _ = std::fs::remove_dir_all(&root);
            eprintln!("{what:?}, {end:?}: queued after {pieces} pieces of work; wrong: {wrong:?}");
            return wrong;
        }
    }
    panic!("not in the queue after {MOST} pieces of work");
}

#[test]
fn a_text_is_sent_or_given_back_whenever_the_session_is_refused() {
    assert_eq!(wrong_after(What::Text, End::Refused), []);
}

#[test]
fn a_text_is_sent_or_given_back_whenever_the_user_quits() {
    assert_eq!(wrong_after(What::Text, End::Quit), []);
}

#[test]
fn a_text_is_sent_or_given_back_whenever_the_worker_crashes() {
    assert_eq!(wrong_after(What::Text, End::Crash), []);
}

#[test]
fn a_file_is_sent_or_given_back_whenever_the_session_is_refused() {
    assert_eq!(wrong_after(What::File, End::Refused), []);
}

#[test]
fn a_file_is_sent_or_given_back_whenever_the_user_quits() {
    assert_eq!(wrong_after(What::File, End::Quit), []);
}

#[test]
fn a_file_is_sent_or_given_back_whenever_the_worker_crashes() {
    assert_eq!(wrong_after(What::File, End::Crash), []);
}

/// The store is stuck, as with a full or broken disk, and the end of the session does not wait
/// long for it. Whatever it does then, it is not said that nothing was sent where it may have
/// been, and the text is back in any case.
#[test]
fn a_text_the_store_is_not_done_with_is_back_and_may_have_been_sent() {
    let limits = Limits {
        stop: Duration::from_millis(100),
        ..Limits::default()
    };
    let mut said = Vec::new();
    for pieces in 0..MOST {
        let root = folder("stuck");
        let ended = with_a_slow_store(async {
            let (mut stage, mut store) = sent(What::Text, &root, limits).await;
            for _ in 0..pieces {
                store.one().await;
            }
            if hears(&mut stage.events, &mut stage.app) {
                return None;
            }
            let started = std::time::Instant::now();
            stage.timelines.stop().await;
            let took = started.elapsed();
            hears(&mut stage.events, &mut stage.app);
            assert_eq!(stage.app.composer.text(), WRITTEN);
            store.end().await;
            let said = stage.app.toast.as_ref().map(|(said, _)| said.clone());
            Some((said.unwrap_or_default(), took))
        });
        let _ = std::fs::remove_dir_all(&root);
        let Some((toast, took)) = ended else {
            break;
        };
        assert!(took < Duration::from_secs(2), "{took:?}");
        said.push(toast);
    }
    let unsure = |said: &str| said.contains("It is not known whether this was sent");
    let not_sent = |said: &str| said.contains("Nothing was sent");
    assert!(said.iter().any(|said| unsure(said)), "{said:?}");
    assert!(said.iter().any(|said| not_sent(said)), "{said:?}");
    // One or the other, and both nowhere.
    let both = |said: &&String| unsure(said) == not_sent(said);
    assert_eq!(said.iter().find(both), None);
}
