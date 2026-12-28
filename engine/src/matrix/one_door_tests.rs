//! Tests for direct sends that go past the room's send queue: forwarding, ending a poll,
//! and an agent's sends and uploads.
//!
//! Each test runs the real worker (and `App` where the UI owns retry or offline refusal) against
//! a stand-in sliding-sync server and checks that:
//! - an in-flight forward or poll end waits when the worker pauses, then goes once on resume;
//! - forwarding, ending a poll, and agent sends ask for new devices after an outage;
//! - forwarding a file from a room that is not encrypted into one that is checks room members
//!   after the download finishes;
//! - an upload held while the write fence goes up gives up immediately and sends no room event
//!   even after the fence comes down;
//! - retrying a forward or poll end after a lost answer reuses the same transaction id, while a
//!   deliberate repeat or a retry after a clear 403 refusal uses a fresh transaction id;
//! - forwarding while offline refuses immediately with a toast before the picker and on choice.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::agent::{AgentCmd, AgentEvent, FileToSend};
use super::rooms::tests::timeline_where;
use super::spaces::fake;
use super::verify::tests::{wait_for, worker_paths};
use super::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, SyncStatus,
    WorkerOptions, spawn_with, test_folder,
};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::config::Config;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::menu::Run;
use crate::modal::Modal;

const ROOM: &str = "!room:localhost";
const SRC: &str = "!src:localhost";
const BOB: &str = "@bob:localhost";
const POLL: &str = "$poll:localhost";
const SRC_TEXT: &str = "$src_text:localhost";
const SRC_REMOTE: &str = "$src_remote:localhost";
const SRC_MEDIA: &str = "$src_media:localhost";
const MEDIA_BYTES: &str = "hello media";
const POLL_KIND: &str = "org.matrix.msc3381.poll";

/// Controls how the stand-in server responds during a test.
struct Turns {
    encrypted: bool,
    /// Whether Bob is joined to [`ROOM`] on the server (included in `/members` and sync count).
    came: AtomicBool,
    /// Whether the sliding-sync room list has already emitted the turn telling Bob joined.
    told_bob: AtomicBool,
    /// Returns HTTP 502 on sliding-sync requests to simulate an outage.
    down: AtomicBool,
    /// Holds sliding-sync requests open until the client closes them (proves `PauseSync` ran).
    hold_sync: AtomicBool,
    /// Number of sliding-sync requests currently held open at the stand-in server.
    held_syncs: Arc<AtomicUsize>,
    /// Delays `/members` responses so late-list timing stays realistic during outage tests.
    late_lists: AtomicBool,
    /// Cuts the TCP connection on `PUT /send/` to simulate a lost server answer.
    cut_send: AtomicBool,
    /// Refuses `PUT /send/` with HTTP 403 `M_FORBIDDEN` to simulate a definite server refusal.
    forbid_send: AtomicBool,
    hold_event: AtomicBool,
    event_way: Arc<Semaphore>,
    hold_download: AtomicBool,
    download_way: Arc<Semaphore>,
    hold_upload: AtomicBool,
    upload_way: Arc<Semaphore>,
    hold_vote: AtomicBool,
    vote_way: Arc<Semaphore>,
    sent_id: AtomicU64,
    /// Transaction ids seen on `PUT /send/` requests to [`ROOM`].
    send_txns: Mutex<Vec<String>>,
}

impl Turns {
    fn new(encrypted: bool, with_bob: bool) -> Self {
        Self {
            encrypted,
            came: AtomicBool::new(with_bob),
            told_bob: AtomicBool::new(with_bob),
            down: AtomicBool::new(false),
            hold_sync: AtomicBool::new(false),
            held_syncs: Arc::new(AtomicUsize::new(0)),
            late_lists: AtomicBool::new(false),
            cut_send: AtomicBool::new(false),
            forbid_send: AtomicBool::new(false),
            hold_event: AtomicBool::new(false),
            event_way: Arc::new(Semaphore::new(0)),
            hold_download: AtomicBool::new(false),
            download_way: Arc::new(Semaphore::new(0)),
            hold_upload: AtomicBool::new(false),
            upload_way: Arc::new(Semaphore::new(0)),
            hold_vote: AtomicBool::new(false),
            vote_way: Arc::new(Semaphore::new(0)),
            sent_id: AtomicU64::new(1),
            send_txns: Mutex::default(),
        }
    }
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

fn member_event(user: &str, membership: &str) -> Value {
    let mut event = fake::state("m.room.member", user, json!({ "membership": membership }));
    event["sender"] = json!(user);
    event
}

fn member_list(people: &[(&str, &str)]) -> String {
    let chunk: Vec<Value> = people
        .iter()
        .map(|(user, state)| member_event(user, state))
        .collect();
    json!({ "chunk": chunk }).to_string()
}

fn poll_event() -> Value {
    let answer = |id: &str| json!({ "id": id, "org.matrix.msc1767.text": id });
    json!({
        "type": format!("{POLL_KIND}.start"),
        "event_id": POLL,
        "room_id": ROOM,
        "sender": fake::ME,
        "origin_server_ts": 1000,
        "content": {
            "org.matrix.msc1767.text": "which",
            "org.matrix.msc3381.poll.start": {
                "question": { "org.matrix.msc1767.text": "which" },
                "kind": "org.matrix.msc3381.poll.disclosed",
                "max_selections": 1,
                "answers": [answer("a"), answer("b")],
            },
        },
    })
}

fn src_text_event() -> Value {
    json!({
        "type": "m.room.message",
        "event_id": SRC_TEXT,
        "room_id": SRC,
        "sender": fake::ME,
        "origin_server_ts": 100,
        "content": { "msgtype": "m.text", "body": "forward me" },
    })
}

fn event_json(path: &str) -> Option<Value> {
    if path.ends_with(&format!("/event/{SRC_TEXT}")) {
        return Some(src_text_event());
    }
    if path.ends_with(&format!("/event/{SRC_REMOTE}")) {
        return Some(json!({
            "type": "m.room.message",
            "event_id": SRC_REMOTE,
            "room_id": SRC,
            "sender": fake::ME,
            "origin_server_ts": 102,
            "content": { "msgtype": "m.text", "body": "remote forward me" },
        }));
    }
    if path.ends_with(&format!("/event/{SRC_MEDIA}")) {
        return Some(json!({
            "type": "m.room.message",
            "event_id": SRC_MEDIA,
            "room_id": SRC,
            "sender": fake::ME,
            "origin_server_ts": 101,
            "content": {
                "msgtype": "m.file",
                "body": "note.txt",
                "filename": "note.txt",
                "url": "mxc://localhost/pic",
                "info": {
                    "mimetype": "text/plain",
                    "size": MEDIA_BYTES.len(),
                },
            },
        }));
    }
    if path.ends_with(&format!("/event/{POLL}")) {
        return Some(poll_event());
    }
    None
}

fn is_send_to_room(request: &fake::Request) -> bool {
    request.method == "PUT" && request.path.contains(&format!("/rooms/{ROOM}/send/"))
}

fn is_encrypted_send(request: &fake::Request) -> bool {
    request.method == "PUT"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/send/m.room.encrypted/"))
}

fn is_poll_vote_send(request: &fake::Request) -> bool {
    request.method == "PUT"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/send/{POLL_KIND}.response/"))
}

fn is_poll_end_send(request: &fake::Request) -> bool {
    request.method == "PUT"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/send/{POLL_KIND}.end/"))
}

fn is_for_room_members(request: &fake::Request) -> bool {
    request.path.contains(&format!("/rooms/{ROOM}/members"))
}

fn is_for_bobs_devices(request: &fake::Request) -> bool {
    request.path.ends_with("/keys/query") && request.body.contains(BOB)
}

fn is_media_upload(request: &fake::Request) -> bool {
    request.method == "POST"
        && request.path.contains("/media/")
        && request.path.ends_with("/upload")
}

fn is_media_download(request: &fake::Request) -> bool {
    request.method == "GET"
        && request.path.contains("/media/")
        && request.path.contains("/download/")
}

fn send_txn(request: &fake::Request) -> Option<String> {
    is_send_to_room(request).then(|| {
        request
            .path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    })
}

fn spawn_worker(root: &Path) -> (MatrixHandle, MatrixEventRx) {
    let options = WorkerOptions {
        list_patience: Duration::from_millis(200),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    spawn_with(worker_paths(root, "one-door"), options)
}

async fn stop(handle: MatrixHandle, mut events: MatrixEventRx) {
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

fn key_press(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn key_release(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Release,
    })
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        app.on_event(key_press(KeyCode::Char(ch)));
    }
}

fn draw_frame(app: &mut App) {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
}

async fn pump_until(
    app: &mut App,
    events: &mut MatrixEventRx,
    what: &str,
    mut on_event: impl FnMut(&MatrixEvent) -> bool,
    mut on_app: impl FnMut(&App) -> bool,
) {
    let step = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = events.recv().await {
            let hit = on_event(&event);
            app.on_matrix(event);
            if hit || on_app(app) {
                return;
            }
        }
        panic!("worker event channel closed while waiting for {what}");
    })
    .await;
    if step.is_err() {
        panic!("timed out waiting for {what}");
    }
}

fn room_summary(id: &str, name: &str) -> super::RoomSummary {
    super::RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: super::RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

fn open_room_in_app(app: &mut App, room_id: &str) {
    if app.open_room_id() == Some(room_id) {
        return;
    }
    app.perform(Action::Focus(Pane::Sidebar));
    for _ in 0..10 {
        app.perform(Action::SidebarOpen);
        if app.open_room_id() == Some(room_id) {
            return;
        }
        app.perform(Action::Focus(Pane::Sidebar));
        app.perform(Action::SidebarDown);
    }
    panic!("could not open {room_id} in App");
}

impl Stage {
    async fn new(name: &str, encrypted: bool, with_bob: bool) -> Self {
        let turns = Arc::new(Turns::new(encrypted, with_bob));
        let now = turns.clone();
        let sync = fake::syncing(move |at| {
            if at == 0 {
                let mut room_state = vec![
                    fake::state("m.room.create", "", json!({ "room_version": "10" })),
                    fake::state("m.room.name", "", json!({ "name": "Target" })),
                    member_event(fake::ME, "join"),
                ];
                if now.encrypted {
                    room_state.push(fake::state(
                        "m.room.encryption",
                        "",
                        json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
                    ));
                }
                let joined = if now.came.load(Ordering::SeqCst) {
                    2
                } else {
                    1
                };
                let src_state = vec![
                    fake::state("m.room.create", "", json!({ "room_version": "10" })),
                    fake::state("m.room.name", "", json!({ "name": "Source" })),
                    member_event(fake::ME, "join"),
                ];
                return Some(json!({
                    ROOM: {
                        "initial": true,
                        "name": "Target",
                        "joined_count": joined,
                        "invited_count": 0,
                        "timeline": [poll_event()],
                        "required_state": room_state,
                    },
                    SRC: {
                        "initial": true,
                        "name": "Source",
                        "joined_count": 1,
                        "invited_count": 0,
                        "timeline": [src_text_event()],
                        "required_state": src_state,
                    },
                }));
            }
            if now.came.load(Ordering::SeqCst) && !now.told_bob.swap(true, Ordering::SeqCst) {
                return Some(json!({
                    ROOM: {
                        "joined_count": 2,
                        "invited_count": 0,
                        "timeline": [],
                        "required_state": [],
                    },
                }));
            }
            None
        });
        let now = turns.clone();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                let path = request.path.as_str();
                if path.ends_with("/members") {
                    let mut people = vec![(fake::ME, "join")];
                    if path.contains(ROOM) && now.came.load(Ordering::SeqCst) {
                        people.push((BOB, "join"));
                    }
                    let body = member_list(&people);
                    return Some(if now.late_lists.load(Ordering::SeqCst) {
                        fake::Reply::Late(body)
                    } else {
                        fake::Reply::Json(body)
                    });
                }
                if path.ends_with("/keys/query") {
                    let mut asked: Value = serde_json::from_str(&request.body).unwrap();
                    for (_, devices) in asked["device_keys"].as_object_mut().unwrap() {
                        *devices = json!({});
                    }
                    let nobody = json!({ "device_keys": asked["device_keys"] });
                    return Some(fake::Reply::Json(nobody.to_string()));
                }
                if request.method == "GET" && path.contains("/state/m.room.encryption") {
                    if path.contains(ROOM) && now.encrypted {
                        let enc = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
                        return Some(fake::Reply::Json(enc.to_string()));
                    }
                    let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                    return Some(fake::Reply::Status(404, none.to_string()));
                }
                if path.contains("/relations/") {
                    return Some(fake::Reply::Json(json!({ "chunk": [] }).to_string()));
                }
                if path.contains("/config") && path.contains("/media/") {
                    let cfg = json!({ "m.upload.size": 25 * 1024 * 1024 });
                    return Some(fake::Reply::Json(cfg.to_string()));
                }
                if is_media_download(request) {
                    let body = MEDIA_BYTES.to_owned();
                    return Some(if now.hold_download.load(Ordering::SeqCst) {
                        fake::Reply::Held(now.download_way.clone(), body)
                    } else {
                        fake::Reply::Json(body)
                    });
                }
                if is_media_upload(request) {
                    let body = json!({ "content_uri": "mxc://localhost/uploaded" }).to_string();
                    return Some(if now.hold_upload.load(Ordering::SeqCst) {
                        fake::Reply::Held(now.upload_way.clone(), body)
                    } else {
                        fake::Reply::Json(body)
                    });
                }
                if let Some(event) = event_json(path) {
                    let body = event.to_string();
                    return Some(if now.hold_event.load(Ordering::SeqCst) {
                        fake::Reply::Held(now.event_way.clone(), body)
                    } else {
                        fake::Reply::Json(body)
                    });
                }
                if let Some(txn) = send_txn(request) {
                    now.send_txns.lock().unwrap().push(txn);
                    if now.cut_send.load(Ordering::SeqCst) {
                        return Some(fake::Reply::Cut);
                    }
                    if now.forbid_send.load(Ordering::SeqCst) {
                        let no = json!({ "errcode": "M_FORBIDDEN", "error": "forbidden" });
                        return Some(fake::Reply::Status(403, no.to_string()));
                    }
                    let id = now.sent_id.fetch_add(1, Ordering::SeqCst);
                    let body = json!({ "event_id": format!("$sent{id}:localhost") }).to_string();
                    if is_poll_vote_send(request) && now.hold_vote.swap(false, Ordering::SeqCst) {
                        return Some(fake::Reply::Held(now.vote_way.clone(), body));
                    }
                    return Some(fake::Reply::Json(body));
                }
                if path.ends_with("simplified_msc3575/sync") && now.hold_sync.load(Ordering::SeqCst)
                {
                    return Some(fake::Reply::UntilClosed(now.held_syncs.clone()));
                }
                let answer = sync(request);
                if path.ends_with("simplified_msc3575/sync") && now.down.load(Ordering::SeqCst) {
                    let down = json!({ "errcode": "M_UNKNOWN", "error": "down" });
                    return Some(fake::Reply::Status(502, down.to_string()));
                }
                answer
            }),
        )
        .await;
        let root = test_folder(&format!("one-door-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        Self {
            server,
            turns,
            root,
        }
    }

    async fn log_in(&self, open_room: bool) -> (MatrixHandle, MatrixEventRx) {
        let (handle, mut events) = spawn_worker(&self.root);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: self.server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        wait_for(&mut events, "initial sync", |e| {
            matches!(e, MatrixEvent::CaughtUp)
        })
        .await;
        if open_room {
            handle.send(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            });
            timeline_where(&mut events, ROOM, 1, |messages| {
                messages.iter().any(|m| m.poll.is_some())
            })
            .await;
        }
        (handle, events)
    }

    async fn log_in_app(&self) -> (App, MatrixEventRx) {
        let (handle, mut events) = spawn_worker(&self.root);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: self.server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let mut app = App::new(&Config::default(), self.root.join("themes"), Some(handle));
        let caught_up = std::cell::Cell::new(false);
        pump_until(
            &mut app,
            &mut events,
            "app login and rooms",
            |ev| {
                if matches!(ev, MatrixEvent::CaughtUp) {
                    caught_up.set(true);
                }
                false
            },
            |app| caught_up.get() && app.rooms.len() >= 2,
        )
        .await;
        (app, events)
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

    /// Sends encrypted messages until the SDK stops querying Bob's devices on its own.
    async fn settle_device_queries(&self, handle: &MatrixHandle) {
        for n in 1..=20 {
            let from = self.server.requests().len();
            handle.send(MatrixCmd::Send {
                send: n,
                room_id: ROOM.to_owned(),
                message: crate::format::parse("warm"),
                reply_to: None,
            });
            self.until("warm message", || {
                self.server.requests()[from..].iter().any(is_encrypted_send)
            })
            .await;
            let asked = self.server.requests();
            if !asked[from..].iter().any(is_for_bobs_devices) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        panic!("SDK kept querying Bob's devices before every message");
    }

    /// Waits until both sync loops are held at the stand-in server, sends `PauseSync`, and
    /// waits until the worker has closed both sync connections.
    async fn pause_sync(&self, handle: &MatrixHandle) {
        self.turns.hold_sync.store(true, Ordering::SeqCst);
        self.until("both syncs held at server", || {
            self.turns.held_syncs.load(Ordering::SeqCst) >= 2
        })
        .await;
        handle.send(MatrixCmd::PauseSync);
        self.until("PauseSync closed both syncs", || {
            self.turns.held_syncs.load(Ordering::SeqCst) == 0
        })
        .await;
        self.turns.hold_sync.store(false, Ordering::SeqCst);
    }

    /// Triggers a sync outage and returns the request count at the moment the server begins
    /// answering again.
    async fn outage_and_return(&self, events: &mut MatrixEventRx) -> usize {
        self.turns.down.store(true, Ordering::SeqCst);
        wait_for(events, "sync failure", |e| {
            matches!(e, MatrixEvent::SyncTrouble(_))
        })
        .await;
        let from = self.server.requests().len();
        self.turns.down.store(false, Ordering::SeqCst);
        wait_for(events, "sync back", |e| {
            matches!(e, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        // Let the room's send queue finish starting so it is enabled again.
        tokio::time::sleep(Duration::from_millis(400)).await;
        from
    }

    fn take_txns(&self) -> Vec<String> {
        std::mem::take(&mut *self.turns.send_txns.lock().unwrap())
    }
}

fn upload_file(name: &str) -> Box<FileToSend> {
    let permit = Arc::new(Semaphore::new(4)).try_acquire_owned().unwrap();
    Box::new(FileToSend {
        name: name.to_owned(),
        bytes: MEDIA_BYTES.as_bytes().to_vec(),
        signature: None,
        caption: Some("note".to_owned()),
        reply_to: None,
        key: None,
        place: permit,
    })
}

// ----- Paused while in flight -----------------------------------------------------------

/// A forward already in flight when the worker pauses must not send while paused, and must
/// still go out once after `ResumeSync`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a forward does not wait for the end of a pause yet"]
async fn forward_waits_when_paused_mid_flight() {
    let stage = Stage::new("forward-paused", true, true).await;
    let (handle, mut events) = stage.log_in(false).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    stage.turns.hold_event.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_REMOTE.to_owned(),
        to_room_id: ROOM.to_owned(),
    });
    stage
        .until("forward event fetch", || {
            stage
                .server
                .requests()
                .iter()
                .any(|r| r.path.ends_with(&format!("/event/{SRC_REMOTE}")))
        })
        .await;
    stage.pause_sync(&handle).await;
    let from = stage.server.requests().len();
    stage.turns.event_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_paused = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    if sent_while_paused != 0 {
        stop(handle, events).await;
        panic!("forward sent while worker was paused ({sent_while_paused} sent)");
    }

    handle.send(MatrixCmd::ResumeSync);
    wait_for(&mut events, "forward succeeded after resume", |e| {
        matches!(e, MatrixEvent::ForwardResult { result: Ok(()), .. })
    })
    .await;
    let sent_after_resume = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_after_resume, 1,
        "forward must send exactly once after resume"
    );
}

/// Ending a poll already waiting for an in-flight vote must not send while paused, and must
/// still go out once after `ResumeSync`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "the end of a poll does not wait for the end of a pause yet"]
async fn end_of_poll_waits_when_paused_mid_flight() {
    let stage = Stage::new("poll-paused", false, false).await;
    let (handle, events) = stage.log_in(true).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    stage.turns.hold_vote.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::VotePoll {
        room_id: ROOM.to_owned(),
        poll_event_id: POLL.to_owned(),
        answers: vec!["a".to_owned()],
    });
    stage
        .until("in-flight poll vote", || {
            stage.server.requests().iter().any(is_poll_vote_send)
        })
        .await;
    handle.send(MatrixCmd::EndPoll {
        room_id: ROOM.to_owned(),
        poll_event_id: POLL.to_owned(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    stage.pause_sync(&handle).await;
    let from = stage.server.requests().len();
    stage.turns.vote_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_paused = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_poll_end_send(r))
        .count();
    if sent_while_paused != 0 {
        stop(handle, events).await;
        panic!("end of poll sent while worker was paused ({sent_while_paused} sent)");
    }

    handle.send(MatrixCmd::ResumeSync);
    stage
        .until("poll end sent after resume", || {
            stage.server.requests()[from..].iter().any(is_poll_end_send)
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent_after_resume = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_poll_end_send(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_after_resume, 1,
        "end of poll must send exactly once after resume"
    );
}

// ----- New devices after an outage ------------------------------------------------------

/// After an outage, forwarding into an encrypted room asks for new devices first.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a forward does not ask for new devices yet"]
async fn forward_asks_for_new_devices_after_an_outage() {
    let stage = Stage::new("forward-devices", true, true).await;
    stage.turns.late_lists.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.log_in(true).await;
    stage.settle_device_queries(&handle).await;
    let from = stage.outage_and_return(&mut events).await;

    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_TEXT.to_owned(),
        to_room_id: ROOM.to_owned(),
    });
    stage
        .until("forwarded event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let asked_bob = asked[from..from + send_pos].iter().any(is_for_bobs_devices);
    stop(handle, events).await;
    assert!(
        asked_bob,
        "forward sent after an outage without asking for Bob's devices"
    );
}

/// After an outage, ending a poll in an encrypted room asks for new devices first.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "the end of a poll does not ask for new devices yet"]
async fn end_of_poll_asks_for_new_devices_after_an_outage() {
    let stage = Stage::new("poll-devices", true, true).await;
    stage.turns.late_lists.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.log_in(true).await;
    stage.settle_device_queries(&handle).await;
    let from = stage.outage_and_return(&mut events).await;

    handle.send(MatrixCmd::EndPoll {
        room_id: ROOM.to_owned(),
        poll_event_id: POLL.to_owned(),
    });
    stage
        .until("poll end event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let asked_bob = asked[from..from + send_pos].iter().any(is_for_bobs_devices);
    stop(handle, events).await;
    assert!(
        asked_bob,
        "end of poll sent after an outage without asking for Bob's devices"
    );
}

/// After an outage, an agent send into an encrypted room asks for new devices first.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "an agent does not ask for new devices yet"]
async fn agent_send_asks_for_new_devices_after_an_outage() {
    let stage = Stage::new("agent-devices", true, true).await;
    stage.turns.late_lists.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.log_in(true).await;
    stage.settle_device_queries(&handle).await;
    let from = stage.outage_and_return(&mut events).await;

    handle.send(MatrixCmd::Agent(AgentCmd::Send {
        request: 1,
        room_id: ROOM.to_owned(),
        text: "hello after outage".to_owned(),
        key: None,
    }));
    stage
        .until("agent encrypted event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let asked_bob = asked[from..from + send_pos].iter().any(is_for_bobs_devices);
    stop(handle, events).await;
    assert!(
        asked_bob,
        "agent send went out after an outage without asking for Bob's devices"
    );
}

// ----- Member check after a slow media download -----------------------------------------

/// Forwarding a file from a room that is not encrypted into one that is must check members
/// after the download finishes, not only before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a forward looks at the members before its download only"]
async fn forward_looks_at_members_after_media_download() {
    let stage = Stage::new("forward-after-dl", true, false).await;
    let (handle, mut events) = stage.log_in(true).await;
    stage
        .until("initial member list", || {
            stage.server.requests().iter().any(is_for_room_members)
        })
        .await;
    // Wait past the follow-up sync turn (`Reply::Late`, 300 ms) so the room list is `Running`.
    tokio::time::sleep(Duration::from_millis(600)).await;
    // Verify the room list is live and members are synced before starting the forward.
    let warm_from = stage.server.requests().len();
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: ROOM.to_owned(),
        message: crate::format::parse("warm"),
        reply_to: None,
    });
    stage
        .until("warm encrypted message", || {
            stage.server.requests()[warm_from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    assert!(
        !stage.server.requests()[warm_from..]
            .iter()
            .any(is_for_room_members),
        "room list was not ready before forward started",
    );

    stage.turns.hold_download.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_MEDIA.to_owned(),
        to_room_id: ROOM.to_owned(),
    });
    stage
        .until("media download started", || {
            stage.server.requests().iter().any(is_media_download)
        })
        .await;

    // While the download is held, sync drops and Bob joins on the server unseen by the room list.
    stage.turns.down.store(true, Ordering::SeqCst);
    wait_for(&mut events, "sync failure during download", |e| {
        matches!(e, MatrixEvent::SyncTrouble(_))
    })
    .await;
    stage.turns.came.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let from = stage.server.requests().len();
    stage.turns.download_way.add_permits(1);
    stage
        .until("forwarded media event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let looked = asked[from..from + send_pos].iter().any(is_for_room_members);
    stop(handle, events).await;
    assert!(
        looked,
        "forward media did not check room members after download"
    );
}

// ----- Upload held, write fence rises, upload let go -> no PUT /send/ -------------------

fn is_unsure_wording(why: &str) -> bool {
    let lower = why.to_lowercase();
    lower.contains("not known") || lower.contains("may or may not")
}

/// An agent upload already uploading when the write fence goes up must give up at once
/// (answering as unsure before the upload finishes) and send no room event even after the
/// fence comes down.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "the upload of an agent is not given up at the write fence yet"]
async fn agent_upload_held_when_fenced_sends_nothing() {
    let stage = Stage::new("agent-upload-fence", true, true).await;
    let (handle, mut events) = stage.log_in(false).await;
    stage.turns.hold_upload.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Agent(AgentCmd::Upload {
        request: 1,
        room_id: ROOM.to_owned(),
        file: upload_file("note.txt"),
    }));
    stage
        .until("agent media upload started", || {
            stage.server.requests().iter().any(is_media_upload)
        })
        .await;

    handle.arm_write_fence();
    // Wait briefly for the immediate fenced refusal while the upload is still held open.
    let early_answer = tokio::time::timeout(Duration::from_millis(800), async {
        while let Some(ev) = events.recv().await {
            if let MatrixEvent::Agent(AgentEvent::Sent { request: 1, result }) = ev {
                return Some(result);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    let from = stage.server.requests().len();
    stage.turns.upload_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_fenced = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    handle.disarm_write_fence();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_after_disarm = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_while_fenced, 0,
        "agent upload sent room event after write fence was armed"
    );
    assert_eq!(
        sent_after_disarm, 0,
        "agent upload sent room event after write fence was disarmed"
    );
    let why = early_answer
        .expect("agent upload did not answer when the write fence went up")
        .expect_err("fenced agent upload must not succeed");
    assert!(
        is_unsure_wording(&why),
        "fenced agent upload answer must say it is not known whether it went, got: {why}"
    );
}

/// Forwarding a file from a room that is not encrypted into one that is, already uploading
/// when the write fence goes up, must give up at once and send no room event even after the
/// fence comes down.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "the upload of a forward is not given up at the write fence yet"]
async fn forward_upload_held_when_fenced_sends_nothing() {
    let stage = Stage::new("forward-upload-fence", true, true).await;
    let (handle, mut events) = stage.log_in(false).await;
    stage.turns.hold_upload.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_MEDIA.to_owned(),
        to_room_id: ROOM.to_owned(),
    });
    stage
        .until("forward media upload started", || {
            stage.server.requests().iter().any(is_media_upload)
        })
        .await;

    handle.arm_write_fence();
    let early_answer = tokio::time::timeout(Duration::from_millis(800), async {
        while let Some(ev) = events.recv().await {
            if let MatrixEvent::ForwardResult { result, .. } = ev {
                return Some(result);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    let from = stage.server.requests().len();
    stage.turns.upload_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_fenced = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    handle.disarm_write_fence();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_after_disarm = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_while_fenced, 0,
        "forward upload sent room event after write fence was armed"
    );
    assert_eq!(
        sent_after_disarm, 0,
        "forward upload sent room event after write fence was disarmed"
    );
    let why = early_answer
        .expect("forward upload did not answer when the write fence went up")
        .expect_err("fenced forward upload must not succeed");
    assert!(
        is_unsure_wording(&why),
        "fenced forward upload answer must say it is not known whether it went, got: {why}"
    );
}

// ----- Lost answer retried through App -> one transaction id at the server --------------

fn trigger_forward(app: &mut App) {
    app.perform(Action::SelectOlder);
    app.perform(Action::ForwardMessage);
    assert!(
        matches!(app.modal, Some(Modal::Palette(_))),
        "forward picker did not open; selected={:?} toast={:?}",
        app.timeline.selected,
        app.toast,
    );
    type_text(app, "Target");
    app.on_event(key_press(KeyCode::Enter));
    assert!(
        app.modal.is_none(),
        "forward picker did not accept Target; rooms={:?}",
        app.rooms
            .iter()
            .map(|r| (&r.id, &r.name))
            .collect::<Vec<_>>(),
    );
}

fn trigger_end_poll(app: &mut App) {
    app.perform(Action::SelectOlder);
    app.perform(Action::ContextMenu);
    for _ in 0..20 {
        let on_end = matches!(
            &app.modal,
            Some(Modal::Menu(menu))
                if menu.items.get(menu.selected).is_some_and(|item| item.run == Some(Run::EndPoll))
        );
        if on_end {
            break;
        }
        app.on_event(key_press(KeyCode::Down));
    }
    draw_frame(app);
    app.on_event(key_press(KeyCode::Enter));
    app.on_event(key_release(KeyCode::Enter));
    draw_frame(app);
    app.on_event(key_press(KeyCode::Enter));
    app.on_event(key_release(KeyCode::Enter));
}

async fn open_src_for_forward(stage: &Stage) -> (App, MatrixEventRx) {
    let (mut app, mut events) = stage.log_in_app().await;
    open_room_in_app(&mut app, SRC);
    pump_until(
        &mut app,
        &mut events,
        "source message loaded",
        |_| false,
        |app| {
            app.rooms
                .iter()
                .find(|r| r.id == SRC)
                .is_some_and(|r| r.messages.iter().any(|m| m.event_id() == Some(SRC_TEXT)))
        },
    )
    .await;
    stage.take_txns();
    (app, events)
}

async fn open_room_for_poll(stage: &Stage) -> (App, MatrixEventRx) {
    let (mut app, mut events) = stage.log_in_app().await;
    open_room_in_app(&mut app, ROOM);
    pump_until(
        &mut app,
        &mut events,
        "poll loaded",
        |_| false,
        |app| {
            app.rooms
                .iter()
                .find(|r| r.id == ROOM)
                .is_some_and(|r| r.messages.iter().any(|m| m.poll.is_some()))
        },
    )
    .await;
    stage.take_txns();
    (app, events)
}

/// Retrying a forward through `App` after a lost server answer must reuse the transaction id.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a forward does not remember its number yet"]
async fn forward_retried_after_lost_answer_reuses_transaction_id() {
    let stage = Stage::new("forward-retry-txn", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;

    stage.turns.cut_send.store(true, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward failure",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Err(_), .. }),
        |_| false,
    )
    .await;

    stage.turns.cut_send.store(false, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward success",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. }),
        |_| false,
    )
    .await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert!(txns.len() >= 2, "expected at least 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        1,
        "forward retry used a new transaction id: {txns:?}"
    );
}

/// Forwarding the same message a second time on purpose after the first succeeded must use a
/// fresh transaction id so the server delivers both copies.
#[tokio::test(flavor = "multi_thread")]
async fn forward_sent_twice_on_purpose_uses_two_transaction_ids() {
    let stage = Stage::new("forward-twice-txn", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;

    for step in ["first forward", "second forward"] {
        trigger_forward(&mut app);
        pump_until(
            &mut app,
            &mut events,
            step,
            |ev| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. }),
            |_| false,
        )
        .await;
    }

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert_eq!(txns.len(), 2, "expected 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        2,
        "deliberate second forward reused transaction id: {txns:?}"
    );
}

/// Retrying a forward after a clear server refusal (`403 M_FORBIDDEN`) must use a fresh
/// transaction id.
#[tokio::test(flavor = "multi_thread")]
async fn forward_retried_after_refusal_uses_new_transaction_id() {
    let stage = Stage::new("forward-refused-txn", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;

    stage.turns.forbid_send.store(true, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward refusal",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Err(_), .. }),
        |_| false,
    )
    .await;

    stage.turns.forbid_send.store(false, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward success after refusal",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. }),
        |_| false,
    )
    .await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert_eq!(txns.len(), 2, "expected 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        2,
        "forward retry after 403 refusal reused transaction id: {txns:?}"
    );
}

/// Retrying a poll end through `App` after a lost server answer must reuse the transaction id.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "the end of a poll does not remember its number yet"]
async fn end_of_poll_retried_after_lost_answer_reuses_transaction_id() {
    let stage = Stage::new("poll-retry-txn", false, false).await;
    let (mut app, mut events) = open_room_for_poll(&stage).await;

    stage.turns.cut_send.store(true, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "poll end failure",
        |_| false,
        |app| {
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| text != "Ending the poll…")
        },
    )
    .await;
    let after_first = stage.turns.send_txns.lock().unwrap().len();
    assert!(after_first >= 1, "first poll end never reached server");

    stage.turns.cut_send.store(false, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    stage
        .until("poll end retry sent", || {
            stage.turns.send_txns.lock().unwrap().len() > after_first
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert!(txns.len() >= 2, "expected at least 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        1,
        "end of poll retry used a new transaction id: {txns:?}"
    );
}

/// Retrying a poll end after a clear server refusal (`403 M_FORBIDDEN`) must use a fresh
/// transaction id.
#[tokio::test(flavor = "multi_thread")]
async fn end_of_poll_retried_after_refusal_uses_new_transaction_id() {
    let stage = Stage::new("poll-refused-txn", false, false).await;
    let (mut app, mut events) = open_room_for_poll(&stage).await;

    stage.turns.forbid_send.store(true, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "poll end refusal",
        |_| false,
        |app| {
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| text != "Ending the poll…")
        },
    )
    .await;
    let after_first = stage.turns.send_txns.lock().unwrap().len();
    assert_eq!(after_first, 1, "expected 1 refused poll end");

    stage.turns.forbid_send.store(false, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    stage
        .until("poll end retry sent after refusal", || {
            stage.turns.send_txns.lock().unwrap().len() > after_first
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert_eq!(txns.len(), 2, "expected 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        2,
        "end of poll retry after 403 refusal reused transaction id: {txns:?}"
    );
}

// ----- Offline forward refused at once (before picker and on room choice) ---------------

/// Forwarding while the connection is down (`Offline`, `Error`, or `Stopped`, with a running
/// worker) must refuse at once with a toast before the picker opens and on room choice, while
/// `NoAnswer` still opens the picker.
#[test]
#[ignore = "the app does not look at the connection before a forward yet"]
fn forward_while_offline_refuses_immediately() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: fake::ME.to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        room_summary(SRC, "Source"),
        room_summary(ROOM, "Target"),
    ]));
    open_room_in_app(&mut app, SRC);
    let mut generation = 1;
    while let Ok(cmd) = commands.try_recv() {
        if let MatrixCmd::OpenRoom {
            room_id,
            generation: g,
        } = cmd
            && room_id == SRC
        {
            generation = g;
        }
    }
    app.on_matrix(MatrixEvent::Timeline {
        room_id: SRC.to_owned(),
        generation,
        messages: vec![crate::model::Message {
            id: SRC_TEXT.to_owned(),
            item: Some(crate::model::ItemRef::Event(SRC_TEXT.to_owned())),
            sender: "alice".to_owned(),
            sender_id: Some(fake::ME.to_owned()),
            body: "forward me".to_owned(),
            ..Default::default()
        }],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}
    app.perform(Action::SelectOlder);

    let down_states: [fn() -> SyncStatus; 3] = [
        || SyncStatus::Offline,
        || SyncStatus::Error("lost".to_owned()),
        || SyncStatus::Stopped,
    ];
    for make_down in down_states {
        let label = format!("{:?}", make_down());

        // Case 1: already down before opening the forward picker -> refuses with toast.
        app.toast = None;
        app.on_matrix(MatrixEvent::Sync(make_down()));
        app.perform(Action::ForwardMessage);
        assert!(
            app.modal.is_none(),
            "forward picker opened while sync was {label}"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| !text.trim().is_empty()),
            "refusing forward before picker showed no toast for {label}"
        );

        // Case 2: picker opened while synced, then sync goes down before choosing room.
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        app.perform(Action::ForwardMessage);
        assert!(
            app.modal.is_some(),
            "forward picker did not open while Synced"
        );
        app.toast = None;
        app.on_matrix(MatrixEvent::Sync(make_down()));
        type_text(&mut app, "Target");
        app.on_event(key_press(KeyCode::Enter));
        let forwarded = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|cmd| matches!(cmd, MatrixCmd::Forward { .. }))
            .count();
        assert_eq!(
            forwarded, 0,
            "forward sent a command while sync was {label}"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| !text.trim().is_empty()),
            "refusing forward on room choice showed no toast for {label}"
        );
        app.modal = None;
    }

    // `NoAnswer` still allows opening the forward picker.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::NoAnswer));
    app.perform(Action::ForwardMessage);
    assert!(
        app.modal.is_some(),
        "forward picker refused while sync was NoAnswer"
    );
}
