//! A played server with the sliding sync, which can hold an answer back, cut it off or refuse, and
//! the real worker (or the app with it) at it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::config::Config;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::agent::FileToSend;
use crate::matrix::rooms::tests::timeline_where;
use crate::matrix::spaces::fake;
use crate::matrix::verify::tests::{wait_for, worker_paths};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, SyncStatus,
    WorkerOptions, spawn_with, test_folder,
};

pub(super) const ROOM: &str = "!room:localhost";
pub(super) const SRC: &str = "!src:localhost";
pub(super) const BOB: &str = "@bob:localhost";
pub(super) const POLL: &str = "$poll:localhost";
pub(super) const SRC_TEXT: &str = "$src_text:localhost";
pub(super) const SRC_REMOTE: &str = "$src_remote:localhost";
pub(super) const SRC_MEDIA: &str = "$src_media:localhost";
pub(super) const MEDIA_BYTES: &str = "hello media";
pub(super) const POLL_KIND: &str = "org.matrix.msc3381.poll";

/// Controls how the stand-in server responds during a test.
pub(super) struct Turns {
    pub(super) encrypted: bool,
    /// Whether Bob is joined to [`ROOM`] on the server (included in `/members` and sync count).
    pub(super) came: AtomicBool,
    /// Whether the sliding-sync room list has already emitted the turn telling Bob joined.
    pub(super) told_bob: AtomicBool,
    /// Returns HTTP 502 on sliding-sync requests to simulate an outage.
    pub(super) down: AtomicBool,
    /// Holds sliding-sync requests open until the client closes them (proves `PauseSync` ran).
    pub(super) hold_sync: AtomicBool,
    /// Number of sliding-sync requests currently held open at the stand-in server.
    pub(super) held_syncs: Arc<AtomicUsize>,
    /// Delays `/members` responses so late-list timing stays realistic during outage tests.
    pub(super) late_lists: AtomicBool,
    /// Cuts the TCP connection on `PUT /send/` to simulate a lost server answer.
    pub(super) cut_send: AtomicBool,
    /// Refuses `PUT /send/` with HTTP 403 `M_FORBIDDEN` to simulate a definite server refusal.
    pub(super) forbid_send: AtomicBool,
    pub(super) hold_event: AtomicBool,
    pub(super) event_way: Arc<Semaphore>,
    pub(super) hold_download: AtomicBool,
    pub(super) download_way: Arc<Semaphore>,
    pub(super) hold_upload: AtomicBool,
    pub(super) upload_way: Arc<Semaphore>,
    pub(super) hold_vote: AtomicBool,
    pub(super) vote_way: Arc<Semaphore>,
    pub(super) sent_id: AtomicU64,
    /// Transaction ids seen on `PUT /send/` requests to [`ROOM`].
    pub(super) send_txns: Mutex<Vec<String>>,
}

impl Turns {
    pub(super) fn new(encrypted: bool, with_bob: bool) -> Self {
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

pub(super) struct Stage {
    pub(super) server: fake::Server,
    pub(super) turns: Arc<Turns>,
    pub(super) root: PathBuf,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(super) fn member_event(user: &str, membership: &str) -> Value {
    let mut event = fake::state("m.room.member", user, json!({ "membership": membership }));
    event["sender"] = json!(user);
    event
}

/// The list of members of `room` as a server answers it. (Each event names the room, or the SDK
/// passes it over.)
pub(super) fn member_list(room: &str, people: &[(&str, &str)]) -> String {
    let in_room = |(user, membership): &(&str, &str)| {
        let mut event = member_event(user, membership);
        event["room_id"] = json!(room);
        event
    };
    let chunk: Vec<Value> = people.iter().map(in_room).collect();
    json!({ "chunk": chunk }).to_string()
}

pub(super) fn poll_event() -> Value {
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

pub(super) fn src_text_event() -> Value {
    json!({
        "type": "m.room.message",
        "event_id": SRC_TEXT,
        "room_id": SRC,
        "sender": fake::ME,
        "origin_server_ts": 100,
        "content": { "msgtype": "m.text", "body": "forward me" },
    })
}

pub(super) fn event_json(path: &str) -> Option<Value> {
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

pub(super) fn is_send_to_room(request: &fake::Request) -> bool {
    request.method == "PUT" && request.path.contains(&format!("/rooms/{ROOM}/send/"))
}

pub(super) fn is_encrypted_send(request: &fake::Request) -> bool {
    request.method == "PUT"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/send/m.room.encrypted/"))
}

pub(super) fn is_poll_vote_send(request: &fake::Request) -> bool {
    request.method == "PUT"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/send/{POLL_KIND}.response/"))
}

pub(super) fn is_poll_end_send(request: &fake::Request) -> bool {
    request.method == "PUT"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/send/{POLL_KIND}.end/"))
}

pub(super) fn is_for_room_members(request: &fake::Request) -> bool {
    request.path.contains(&format!("/rooms/{ROOM}/members"))
}

pub(super) fn is_for_bobs_devices(request: &fake::Request) -> bool {
    request.path.ends_with("/keys/query") && request.body.contains(BOB)
}

pub(super) fn is_media_upload(request: &fake::Request) -> bool {
    request.method == "POST"
        && request.path.contains("/media/")
        && request.path.ends_with("/upload")
}

pub(super) fn is_media_download(request: &fake::Request) -> bool {
    request.method == "GET"
        && request.path.contains("/media/")
        && request.path.contains("/download/")
}

pub(super) fn send_txn(request: &fake::Request) -> Option<String> {
    is_send_to_room(request).then(|| {
        request
            .path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    })
}

pub(super) fn options() -> WorkerOptions {
    WorkerOptions {
        list_patience: Duration::from_millis(200),
        ..WorkerOptions::agent(SecretStoreMode::File)
    }
}

pub(super) fn spawn_worker(root: &Path) -> (MatrixHandle, MatrixEventRx) {
    spawn_with(worker_paths(root, "direct"), options())
}

pub(super) async fn stop(handle: MatrixHandle, mut events: MatrixEventRx) {
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

pub(super) fn key_press(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        app.on_event(key_press(KeyCode::Char(ch)));
    }
}

pub(super) async fn pump_until(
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

pub(super) fn open_room_in_app(app: &mut App, room_id: &str) {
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
    pub(super) async fn new(name: &str, encrypted: bool, with_bob: bool) -> Self {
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
                    let room = if path.contains(SRC) { SRC } else { ROOM };
                    let mut people = vec![(fake::ME, "join")];
                    if room == ROOM && now.came.load(Ordering::SeqCst) {
                        people.push((BOB, "join"));
                    }
                    let body = member_list(room, &people);
                    return Some(if now.late_lists.load(Ordering::SeqCst) {
                        fake::Reply::Late(body)
                    } else {
                        fake::Reply::Json(body)
                    });
                }
                if path.ends_with("/keys/query") {
                    return Some(fake::nobody_has_a_device(request));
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
                // (Before the sync is asked: it tells its news once.)
                if path.ends_with("simplified_msc3575/sync") && now.down.load(Ordering::SeqCst) {
                    let down = json!({ "errcode": "M_UNKNOWN", "error": "down" });
                    return Some(fake::Reply::Status(502, down.to_string()));
                }
                sync(request)
            }),
        )
        .await;
        let root = test_folder(&format!("direct-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        Self {
            server,
            turns,
            root,
        }
    }

    pub(super) async fn log_in(&self, open_room: bool) -> (MatrixHandle, MatrixEventRx) {
        self.log_in_with(options(), open_room).await
    }

    pub(super) async fn log_in_with(
        &self,
        options: WorkerOptions,
        open_room: bool,
    ) -> (MatrixHandle, MatrixEventRx) {
        let (handle, mut events) = spawn_with(worker_paths(&self.root, "direct"), options);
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

    pub(super) async fn log_in_app(&self) -> (App, MatrixEventRx) {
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
            // (The names come a moment after the rooms, and a room is chosen by its name.)
            |app| {
                let named = |name| app.rooms.iter().any(|room| room.name == name);
                caught_up.get() && named("Source") && named("Target")
            },
        )
        .await;
        (app, events)
    }

    pub(super) async fn until(&self, what: &str, there: impl Fn() -> bool) {
        for _ in 0..2000 {
            if there() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Sends encrypted messages until the SDK stops querying Bob's devices on its own.
    pub(super) async fn settle_device_queries(&self, handle: &MatrixHandle) {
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
    pub(super) async fn pause_sync(&self, handle: &MatrixHandle) {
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

    /// From now on the server answers no sync. Ends once the app says so, and says nothing else of
    /// the sync for twice its `patience`. By then the owner of the send queues, which has a task of
    /// its own, knows of the silence, too: on a busy computer it can hear of it a moment after the
    /// app has. And no late answer of before is on its way any more that would end it.
    pub(super) async fn falls_silent(&self, events: &mut MatrixEventRx, patience: Duration) {
        self.turns.hold_sync.store(true, Ordering::SeqCst);
        self.until("both syncs held at server", || {
            self.turns.held_syncs.load(Ordering::SeqCst) >= 2
        })
        .await;
        let lasts = async {
            let mut says_so = false;
            loop {
                match tokio::time::timeout(patience * 2, events.recv()).await {
                    Ok(event) => {
                        if let MatrixEvent::Sync(status) = event.expect("worker stopped") {
                            says_so = status == SyncStatus::NoAnswer;
                        }
                    }
                    Err(_) if says_so => return,
                    Err(_) => {}
                }
            }
        };
        let lasts = tokio::time::timeout(Duration::from_secs(60), lasts).await;
        lasts.expect("the app does not say that no answer comes");
    }

    /// Triggers a sync outage and returns the request count at the moment the server begins
    /// answering again.
    pub(super) async fn outage_and_return(&self, events: &mut MatrixEventRx) -> usize {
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

    pub(super) fn take_txns(&self) -> Vec<String> {
        std::mem::take(&mut *self.turns.send_txns.lock().unwrap())
    }
}

pub(super) fn upload_file(name: &str) -> Box<FileToSend> {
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
