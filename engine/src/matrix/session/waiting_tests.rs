//! What waits in the send queue when the session ends for good: the app with the real worker,
//! at a stand-in for a server with the sliding sync.

mod on_a_server;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::join_all;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};

use super::tests::{DISK, TestKeyring, end, logged_in, logged_in_target, temp_paths};
use super::{
    Login, RestoreOutcome, Saving, SecretStoreMode, commit_fresh_session, commit_preserved_reauth,
    left_queues, mark_ended, mark_queue_taken, mark_soft_logout, open_queue_with, open_state_store,
    read_saved, restore_with, write_field,
};
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::drafts::list::{Ask, all_in};
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::verify::tests::worker_paths;
use crate::matrix::waited::Place;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, WorkerOptions, spawn_with,
};
use crate::modal::Modal;
use crate::model::SendState;

/// Where a message waits, and another room.
const ROOM: &str = "!waits:localhost";
const OTHER: &str = "!other:localhost";
const WRITTEN: &str = "meet me at eight";
const AFTER_IT: &str = "written after the login";
const ROUNDS: usize = 10;

/// What the server says of the session it has made.
#[derive(Clone, Copy, PartialEq)]
enum Ended {
    /// Its device was signed out, from another client say: a login makes a new one.
    ForGood,
    /// Its token is over: a login goes on with the same device.
    Softly,
}

#[derive(Default)]
struct Turns {
    /// No connection to it.
    away: AtomicBool,
    ended: Mutex<Option<Ended>>,
    /// The next login is refused.
    refuses: AtomicBool,
    /// A login again gets another device than the one it asks for.
    forgets_devices: AtomicBool,
    logins: AtomicUsize,
    /// The messages it took, in order.
    taken: Mutex<Vec<String>>,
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

fn room(name: &str) -> Value {
    json!({
        "initial": true,
        "name": name,
        "joined_count": 1,
        "invited_count": 0,
        "timeline": [],
        "required_state": [
            fake::state("m.room.create", "", json!({ "room_version": "10" })),
            fake::state("m.room.name", "", json!({ "name": name })),
            fake::state("m.room.member", fake::ME, json!({ "membership": "join" })),
        ],
    })
}

impl Stage {
    async fn new(name: &str) -> Self {
        let turns = Arc::new(Turns::default());
        let now = turns.clone();
        let sync = fake::syncing(|at| {
            (at == 0).then(|| json!({ ROOM: room("Waits"), OTHER: room("Other") }))
        });
        let answer = move |request: &fake::Request| {
            if now.away.load(Ordering::SeqCst) {
                return Some(Reply::Cut);
            }
            let path = request.path.as_str();
            if path.ends_with("/login") && request.method == "POST" {
                // Whoever comes back after the end is a new device; the same one says so.
                if now.refuses.swap(false, Ordering::SeqCst) {
                    let no = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
                    return Some(Reply::Status(403, no.to_string()));
                }
                let made = now.logins.fetch_add(1, Ordering::SeqCst) + 1;
                let asked: Value = serde_json::from_str(&request.body).unwrap_or_default();
                let forgotten = now.forgets_devices.load(Ordering::SeqCst);
                let device = match asked["device_id"].as_str().filter(|_| !forgotten) {
                    Some(device) => device.to_owned(),
                    None => format!("DEVICE{made}"),
                };
                let user = match asked["identifier"]["user"].as_str() {
                    Some("bob") => "@bob:localhost",
                    _ => fake::ME,
                };
                let login = json!({
                    "user_id": user, "device_id": device, "access_token": format!("token{made}"),
                });
                return Some(Reply::Json(login.to_string()));
            }
            let open = path.ends_with("/versions") || path.ends_with("/login");
            if let Some(ended) = *now.ended.lock().unwrap()
                && !open
            {
                let over = json!({
                    "errcode": "M_UNKNOWN_TOKEN", "error": "over",
                    "soft_logout": ended == Ended::Softly,
                });
                return Some(Reply::Status(401, over.to_string()));
            }
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                return Some(Reply::Status(404, none.to_string()));
            }
            if is_message(request) {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let next = NEXT.fetch_add(1, Ordering::Relaxed);
                now.taken.lock().unwrap().push(request.body.clone());
                let taken = json!({ "event_id": format!("$sent{next}:localhost") });
                return Some(Reply::Json(taken.to_string()));
            }
            sync(request)
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let root = std::env::temp_dir().join(format!("mr-waits-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Self {
            server,
            turns,
            root,
        }
    }

    fn connected(&self, connected: bool) {
        self.turns.away.store(!connected, Ordering::SeqCst);
    }

    /// Whether the server took a message that says `text`.
    fn has(&self, text: &str) -> bool {
        let taken = self.turns.taken.lock().unwrap();
        taken.iter().any(|message| message.contains(text))
    }
}

fn is_message(request: &fake::Request) -> bool {
    request.method == "PUT" && request.path.contains("/send/")
}

/// The app and its worker.
struct Person {
    app: App,
    worker: MatrixHandle,
    events: MatrixEventRx,
    /// Where the worker said that there are drafts again, each time it did.
    came_back: Vec<Option<Vec<Place>>>,
}

impl Person {
    fn starts(root: &Path) -> Self {
        let options = WorkerOptions {
            // It opens over the composer whenever the server has answered, and takes the keys.
            recovery_hint: false,
            ..WorkerOptions::app(SecretStoreMode::File, false)
        };
        let (worker, events) = spawn_with(worker_paths(root, "app"), options);
        let app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(worker.clone()),
            crate::theme::ColorScheme::Dark,
        );
        Self {
            app,
            worker,
            events,
            came_back: Vec::new(),
        }
    }

    fn takes(&mut self, event: MatrixEvent) {
        if let MatrixEvent::DraftsCameBack(places) = &event {
            self.came_back.push(places.clone());
        }
        self.app.on_matrix(event);
    }

    /// Goes on until `ready`.
    async fn until(&mut self, what: &str, ready: impl Fn(&App) -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(60);
        while !ready(&self.app) {
            if tokio::time::Instant::now() > end {
                panic!("waited too long for {what}:\n{}", self.screen());
            }
            let next = tokio::time::timeout(Duration::from_millis(50), self.events.recv());
            match next.await {
                Ok(Some(event)) => self.takes(event),
                Ok(None) => panic!("the worker stopped before {what}"),
                Err(_) => {}
            }
            self.app.on_tick();
        }
    }

    async fn logs_in(&mut self, server: &fake::Server) {
        self.asks_to_log_in("alice", server);
        self.until("the rooms", has_rooms).await;
    }

    fn asks_to_log_in(&self, user: &str, server: &fake::Server) {
        self.worker.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: user.into(),
            password: String::from("pw").into(),
        });
    }

    /// The server ends the session for good, which shows at its next answer.
    async fn is_logged_out(&mut self, stage: &Stage) {
        *stage.turns.ended.lock().unwrap() = Some(Ended::ForGood);
        stage.connected(true);
        self.worker.send(MatrixCmd::NudgeSync);
        self.until("the login screen", at_the_login).await;
        *stage.turns.ended.lock().unwrap() = None;
    }

    /// What the user is told of what waited.
    async fn told(&mut self) -> String {
        self.until("the notice", |app| said(app).contains("waiting"))
            .await;
        // It counts as told once it was on the screen, which the next tick notices, and once the
        // shell has said that there is no drafts file.
        let me = self.app.user_id.clone().unwrap();
        self.app.no_pending_drafts_file(&me);
        self.screen();
        self.app.on_tick();
        said(&self.app).to_owned()
    }

    /// Sends what is in the composer, which the user has seen.
    async fn sends(&mut self) {
        self.screen();
        self.app.after_a_pause();
        self.app.on_event(key(KeyCode::Enter));
        self.until("the empty composer", |app| app.composer.text().is_empty())
            .await;
    }

    /// The message is in the composer of its room, and was not sent by itself.
    async fn has_it_back(&mut self, stage: &Stage) {
        self.opens(ROOM);
        self.until("the draft", |app| app.composer.text() == WRITTEN)
            .await;
        assert!(!stage.has(WRITTEN));
    }

    fn opens(&mut self, id: &str) {
        let index = self.app.rooms.iter().position(|room| room.id == id);
        self.app.perform(Action::OpenRoom(index.unwrap()));
        assert_eq!(self.app.open_room_id(), Some(id));
    }

    /// (After a look at the screen, which may have changed just now.)
    fn writes(&mut self, text: &str) {
        self.screen();
        self.app.after_a_pause();
        for c in text.chars() {
            self.app.on_event(key(KeyCode::Char(c)));
        }
        self.app.on_event(key(KeyCode::Enter));
    }

    fn types(&mut self, text: &str) {
        for c in text.chars() {
            self.app.on_event(key(KeyCode::Char(c)));
        }
    }

    /// `text` is in the composer of the room.
    async fn has_drafted(&mut self, room: &str, text: &str) {
        self.opens(room);
        self.until("the draft", |app| app.composer.text() == text)
            .await;
    }

    /// [`WRITTEN`] is in the send queue, and could not be sent.
    async fn until_it_waits(&mut self) {
        self.until("the message to wait", |app| {
            waits(app) && app.composer.text().is_empty()
        })
        .await;
    }

    fn screen(&mut self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut self.app))
            .unwrap();
        let cells = terminal.backend().buffer().content();
        let rows = cells.chunks(100).map(|row| {
            let row: String = row.iter().map(|cell| cell.symbol()).collect();
            row.trim_end().to_owned()
        });
        rows.filter(|row| !row.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn quits(mut self) {
        self.worker.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
    }
}

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn at_the_login(app: &App) -> bool {
    matches!(app.modal, Some(Modal::Login(_)))
}

fn has_rooms(app: &App) -> bool {
    app.rooms.len() == 2
}

fn said(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text)
}

/// [`WRITTEN`] is on the screen as not sent yet.
fn waits(app: &App) -> bool {
    let mut messages = app.rooms.iter().flat_map(|room| &room.messages);
    messages.any(|message| message.body == WRITTEN && message.state == SendState::Sending)
}

/// What became of [`WRITTEN`], which waited when the session ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Became {
    Sent,
    /// It is in the composer again.
    GivenBack,
    /// It is still in the room, and has to be tried again by hand.
    Failed,
    /// It is nowhere.
    Lost,
}

/// A message is written without a connection, the server ends the session meanwhile, and the
/// user logs in again. What became of the message, and what the user has read by then: the
/// login screen, and the room after the login.
async fn after_the_end(name: &str, ended: Ended) -> (Became, String) {
    let stage = Stage::new(name).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    alice.writes(WRITTEN);
    alice.until_it_waits().await;

    *stage.turns.ended.lock().unwrap() = Some(ended);
    stage.connected(true);
    alice.worker.send(MatrixCmd::NudgeSync);
    alice
        .until("the login screen", |app| {
            matches!(app.modal, Some(Modal::Login(_)))
        })
        .await;
    let mut said = alice.screen();
    assert!(!stage.has(WRITTEN));

    *stage.turns.ended.lock().unwrap() = None;
    match ended {
        Ended::ForGood => alice.logs_in(&stage.server).await,
        Ended::Softly => {
            alice.worker.send(MatrixCmd::ReauthPassword {
                password: String::from("pw").into(),
            });
            alice.until("the rooms", |app| app.rooms.len() == 2).await;
        }
    }
    alice.opens(ROOM);
    let given_back = |app: &App| app.composer.text().contains(WRITTEN);
    let failed = |app: &App| {
        let mut messages = app.rooms.iter().flat_map(|room| &room.messages);
        messages.any(|message| message.body == WRITTEN && message.state == SendState::Failed)
    };
    if given_back(&alice.app) {
        return (Became::GivenBack, said);
    }
    // What a room sends goes out in its order: once this one is at the server, so is all that
    // waited before it.
    alice.writes(AFTER_IT);
    alice
        .until("the next message to go out", |app| {
            stage.has(AFTER_IT) || given_back(app) || failed(app)
        })
        .await;
    said.push_str("\n\n");
    said.push_str(&alice.screen());
    let became = if stage.has(WRITTEN) {
        Became::Sent
    } else if given_back(&alice.app) {
        Became::GivenBack
    } else if failed(&alice.app) {
        Became::Failed
    } else {
        Became::Lost
    };
    (became, said)
}

/// Runs [`after_the_end`] in [`ROUNDS`] sessions at once.
async fn rounds(name: &str, ended: Ended) -> Vec<(Became, String)> {
    join_all((0..ROUNDS).map(|round| async move {
        let name = format!("{name}-{round}");
        after_the_end(&name, ended).await
    }))
    .await
}

/// The device was signed out from another client while a message waited for the connection. The
/// login after it is a new device with a new store, and the message is not in it: it has to be
/// the user's again.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_when_the_session_ended_for_good_is_the_users_again() {
    let rounds = rounds("for-good", Ended::ForGood).await;
    let lost = rounds.iter().filter(|(became, _)| *became == Became::Lost);
    let lost = lost.count();
    let (_, said) = &rounds[0];
    assert_eq!(
        lost, 0,
        "lost {lost} times out of {ROUNDS}, and this is all that was said:\n{said}"
    );
}

/// With the same device after it the store stays, and the message goes out.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_at_a_soft_logout_goes_out_after_the_login() {
    for (became, said) in rounds("softly", Ended::Softly).await {
        assert_eq!(became, Became::Sent, "{said}");
    }
}

/// What a user reads at "Log out", in the settings or in the form for a login again.
fn warns(app: &App) -> bool {
    let says = |words: String| words.contains("1 message is not sent yet");
    match at_the_login(app) {
        true => says(app.logout_offer()),
        false => app.logout_losses().is_some_and(says),
    }
}

/// A message waited when the app was closed, and it is started again without a connection. Its
/// room was not opened since: "Log out", which drops it, says so all the same. Once it is sent,
/// the question does not say it any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_warns_of_what_waits_in_a_room_that_was_not_opened_since_the_start() {
    let stage = Stage::new("logout").await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    alice.writes(WRITTEN);
    alice.until_it_waits().await;
    alice.opens(OTHER);
    alice.quits().await;

    let mut alice = Person::starts(&stage.root);
    // (As the app does that was closed there.)
    alice.app.set_reopen_room(OTHER.to_owned());
    alice.until("the rooms", has_rooms).await;
    assert_eq!(alice.app.open_room_id(), Some(OTHER));
    alice.app.perform(Action::OpenSettings);
    alice
        .until("the answer", |app| app.queued.is_answered())
        .await;
    assert!(warns(&alice.app));

    stage.connected(true);
    alice.worker.send(MatrixCmd::NudgeSync);
    alice.until("it to go out", |_| stage.has(WRITTEN)).await;
    alice
        .app
        .set_window_asks(Some(crate::app::question::About::Logout));
    alice.until("the warning to go", |app| !warns(app)).await;
    alice.quits().await;
}

/// The same at the form for a login again, which has a "Log out", too: no session runs there.
#[tokio::test(flavor = "multi_thread")]
async fn the_form_for_a_login_again_warns_of_what_waits() {
    for waits in [true, false] {
        let stage = Stage::new(&format!("form-{waits}")).await;
        let mut alice = Person::starts(&stage.root);
        alice.logs_in(&stage.server).await;
        alice.opens(ROOM);
        if waits {
            stage.connected(false);
            alice.writes(WRITTEN);
            alice.until_it_waits().await;
        }
        *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
        stage.connected(true);
        alice.worker.send(MatrixCmd::NudgeSync);
        alice.until("the login screen", at_the_login).await;
        alice
            .until("the answer", |app| app.queued.is_answered())
            .await;
        assert_eq!(warns(&alice.app), waits);
        alice.quits().await;

        // And at the next start.
        let mut alice = Person::starts(&stage.root);
        alice.until("the login screen", at_the_login).await;
        alice
            .until("the answer", |app| app.queued.is_answered())
            .await;
        assert_eq!(warns(&alice.app), waits);
        alice.quits().await;
    }
}

/// [`WRITTEN`] is written without a connection, and the server ends the session meanwhile.
async fn waits_at_the_end(name: &str) -> (Stage, Person) {
    let stage = Stage::new(name).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    alice.writes(WRITTEN);
    alice.until_it_waits().await;
    alice.is_logged_out(&stage).await;
    (stage, alice)
}

/// The app is closed at the login screen, and the first try to log in fails: neither loses the
/// message. Where it is the user is told once.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_is_there_after_a_restart_and_a_login_that_failed() {
    let (stage, alice) = waits_at_the_end("restart").await;
    alice.quits().await;
    let mut alice = Person::starts(&stage.root);
    alice.until("the login screen", at_the_login).await;
    stage.turns.refuses.store(true, Ordering::SeqCst);
    alice.asks_to_log_in("alice", &stage.server);
    let refused = |app: &App| match &app.modal {
        Some(Modal::Login(form)) => form.error.is_some(),
        _ => false,
    };
    alice.until("the refusal", refused).await;
    alice.logs_in(&stage.server).await;
    let told =
        "A message was still waiting when the session ended: it is back as a draft in Waits.";
    assert_eq!(alice.told().await, told);
    alice.has_it_back(&stage).await;
    alice.quits().await;

    // At the next start it is a draft like any other.
    let mut alice = Person::starts(&stage.root);
    alice.until("the rooms", has_rooms).await;
    alice.has_it_back(&stage).await;
    alice.sends().await;
    alice.until("it to go out", |_| stage.has(WRITTEN)).await;
    assert!(!said(&alice.app).contains("waiting"));
    alice.quits().await;
}

/// Another account logs in before the first one comes back: it learns nothing of what waits.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_stays_for_its_own_account() {
    let (stage, mut app) = waits_at_the_end("another").await;
    app.asks_to_log_in("bob", &stage.server);
    app.until("the rooms", has_rooms).await;
    app.opens(ROOM);
    app.writes(AFTER_IT);
    app.until("the message to go out", |_| stage.has(AFTER_IT))
        .await;
    let screen = app.screen();
    assert!(!screen.contains(WRITTEN), "{screen}");
    assert!(!screen.contains("waiting"), "{screen}");
    app.is_logged_out(&stage).await;

    app.logs_in(&stage.server).await;
    app.told().await;
    app.has_it_back(&stage).await;
    app.quits().await;
}

/// The message came back, and the session ends for good once more: if it was sent meanwhile, it
/// does not come again, and if not, it still is a draft.
#[tokio::test(flavor = "multi_thread")]
async fn a_third_login_brings_only_what_was_not_sent() {
    for sent in [true, false] {
        let (stage, mut alice) = waits_at_the_end(&format!("third-{sent}")).await;
        alice.logs_in(&stage.server).await;
        alice.told().await;
        if sent {
            alice.has_it_back(&stage).await;
            alice.sends().await;
            alice.until("it to go out", |_| stage.has(WRITTEN)).await;
        }
        alice.is_logged_out(&stage).await;
        alice.logs_in(&stage.server).await;
        if sent {
            alice.opens(ROOM);
            alice.writes(AFTER_IT);
            alice
                .until("the next to go out", |_| stage.has(AFTER_IT))
                .await;
            let taken = stage.turns.taken.lock().unwrap().clone();
            let times = taken.iter().filter(|message| message.contains(WRITTEN));
            assert_eq!(times.count(), 1);
        } else {
            alice.has_it_back(&stage).await;
        }
        alice.quits().await;
    }
}

const BEGUN: &str = "and bring the map";

/// [`waits_at_the_end`], with [`BEGUN`] in the composer below it.
async fn waits_above_a_draft(name: &str) -> (Stage, Person) {
    let stage = Stage::new(name).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    alice.writes(WRITTEN);
    alice.until_it_waits().await;
    for c in BEGUN.chars() {
        alice.app.on_event(key(KeyCode::Char(c)));
    }
    alice.is_logged_out(&stage).await;
    (stage, alice)
}

fn has_both(app: &App) -> bool {
    app.composer.text() == format!("{WRITTEN}\n\n{BEGUN}")
}

/// The app keeps the draft of a room over the end of the session, and a message waited in the
/// same room: both are there after the login, in the order they were written, and at the start
/// after that.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_kept_over_the_end_stands_below_what_waited() {
    let (stage, mut alice) = waits_above_a_draft("draft").await;
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    alice.until("both", has_both).await;
    alice.opens(OTHER);
    alice.opens(ROOM);
    assert!(has_both(&alice.app));
    alice.quits().await;

    let mut alice = Person::starts(&stage.root);
    alice.until("the rooms", has_rooms).await;
    alice.opens(ROOM);
    alice.until("both", has_both).await;
    assert!(!stage.has(WRITTEN));
    alice.quits().await;
}

/// The same with the app closed at the login screen, so that the draft is in the drafts file.
/// The run that logs in ends before it has read that file: the next one does. And a file of
/// 1.9.3, which wrote the draft as the newer one of the two, is read in the run that logs in.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_in_the_drafts_file_goes_below_what_waited() {
    for of_an_older_build in [false, true] {
        let name = format!("file-{of_an_older_build}");
        let (stage, mut alice) = waits_above_a_draft(&name).await;
        let file = alice.app.take_unsaved_drafts_for_quit().expect("a draft");
        let mut drafts = file.drafts;
        alice.quits().await;

        let mut alice = Person::starts(&stage.root);
        alice.until("the login screen", at_the_login).await;
        alice.logs_in(&stage.server).await;
        if of_an_older_build {
            for draft in &mut drafts {
                draft.below_stored = false;
            }
        } else {
            alice.quits().await;
            alice = Person::starts(&stage.root);
            alice.until("the rooms", has_rooms).await;
        }
        assert!(alice.app.restore_and_flush_pending_drafts(fake::ME, drafts));
        alice.opens(ROOM);
        alice.until("both", has_both).await;
        alice.quits().await;

        let mut alice = Person::starts(&stage.root);
        alice.until("the rooms", has_rooms).await;
        alice.opens(ROOM);
        alice.until("both", has_both).await;
        alice.quits().await;
    }
}

const ELSEWHERE: &str = "a word about the other one";
const IN_THREAD: &str = "half an answer";
const THREAD: &str = "$thread:localhost";

/// The drafts in the store of the session at `root`, by room and thread. (The app is closed.)
async fn drafts_at(root: &Path) -> Vec<(Place, String)> {
    let paths = worker_paths(root, "app");
    let passphrase = read_saved(&DISK, &paths).unwrap().passphrase.unwrap();
    let store = open_state_store(&paths, &passphrase).await.unwrap();
    let store = store.expect("there is one");
    let soon = crate::time::Instant::now() + Duration::from_secs(60);
    let found = all_in(&store, Vec::new(), Ask::All, soon).await.unwrap();
    let mut drafts = found.drafts;
    store.close().await.unwrap();
    drafts.sort();
    drafts
}

fn all_three() -> Vec<(Place, String)> {
    let thread = Some(THREAD.to_owned());
    let mut all = vec![
        ((ROOM.to_owned(), None), BEGUN.to_owned()),
        ((ROOM.to_owned(), thread), IN_THREAD.to_owned()),
        ((OTHER.to_owned(), None), ELSEWHERE.to_owned()),
    ];
    all.sort();
    all
}

/// Alice has begun a message in each of the two rooms and in a thread, and starts the app again,
/// which opens the second room.
async fn has_begun_three(name: &str) -> (Stage, Person) {
    let stage = Stage::new(name).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    alice.types(BEGUN);
    alice.opens(OTHER);
    alice.types(ELSEWHERE);
    alice.opens(ROOM);
    alice.worker.send(MatrixCmd::InThread {
        root: THREAD.to_owned(),
        command: Box::new(MatrixCmd::SaveDraft {
            room_id: ROOM.to_owned(),
            text: IN_THREAD.to_owned(),
            below_stored: false,
            tell: false,
        }),
    });
    alice.quits().await;
    assert_eq!(drafts_at(&stage.root).await, all_three());

    let mut alice = Person::starts(&stage.root);
    alice.app.set_reopen_room(OTHER.to_owned());
    alice.until("the rooms", has_rooms).await;
    assert_eq!(alice.app.open_room_id(), Some(OTHER));
    (stage, alice)
}

/// Drafts that nobody has looked at since the start are in the store alone, which a login on a
/// new device sets aside: they come back all the same, each once, and nothing is said of them.
/// So they do if the app was closed at the login screen (and wrote no drafts file, as a page
/// that is loaded anew does not); if the login gets another device than the one it asked for;
/// and after another account, which sees nothing of them.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_of_conversations_that_were_not_opened_come_back_after_the_end() {
    for way in ["at once", "restart", "another device", "after bob"] {
        let name = format!("begun-{}", way.replace(' ', "-"));
        let (stage, mut alice) = has_begun_three(&name).await;
        if way == "another device" {
            *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
            alice.worker.send(MatrixCmd::NudgeSync);
            alice.until("the login screen", at_the_login).await;
            *stage.turns.ended.lock().unwrap() = None;
            stage.turns.forgets_devices.store(true, Ordering::SeqCst);
            alice.worker.send(MatrixCmd::ReauthPassword {
                password: String::from("pw").into(),
            });
            alice
                .until("the rooms", |app| !at_the_login(app) && has_rooms(app))
                .await;
        } else {
            alice.is_logged_out(&stage).await;
            if way == "restart" {
                alice.quits().await;
                alice = Person::starts(&stage.root);
                alice.until("the login screen", at_the_login).await;
            }
            if way == "after bob" {
                alice.asks_to_log_in("bob", &stage.server);
                alice.until("the rooms", has_rooms).await;
                alice.opens(ROOM);
                alice.writes(AFTER_IT);
                alice
                    .until("the message to go out", |_| stage.has(AFTER_IT))
                    .await;
                alice.is_logged_out(&stage).await;
            }
            alice.logs_in(&stage.server).await;
        }
        assert!(!alice.screen().contains("waiting"), "{way}");
        alice.has_drafted(ROOM, BEGUN).await;
        alice.has_drafted(OTHER, ELSEWHERE).await;
        alice.quits().await;
        assert_eq!(drafts_at(&stage.root).await, all_three(), "{way}");

        // At the next start they are drafts like any other: what is sent does not come again.
        let mut alice = Person::starts(&stage.root);
        alice.until("the rooms", has_rooms).await;
        alice.has_drafted(ROOM, BEGUN).await;
        alice.sends().await;
        alice.until("it to go out", |_| stage.has(BEGUN)).await;
        alice.is_logged_out(&stage).await;
        alice.logs_in(&stage.server).await;
        alice.has_drafted(OTHER, ELSEWHERE).await;
        alice.quits().await;
        let left = drafts_at(&stage.root).await;
        let texts: Vec<&str> = left.iter().map(|(_, text)| &**text).collect();
        assert_eq!(texts.len(), 2, "{way}");
        assert!(
            !texts.contains(&BEGUN) && texts.contains(&IN_THREAD),
            "{way}"
        );
        let taken = stage.turns.taken.lock().unwrap().clone();
        let once = taken.iter().filter(|it| it.contains(BEGUN));
        assert_eq!(once.count(), 1, "{way}");
    }
}

/// "Log out" in the settings names the drafts of all rooms and threads, though two of the three
/// were not opened since the start, and counts as they are written, sent and deleted. So it does
/// at the login screen once the session has expired, also at the next start there.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_names_all_drafts_before_it_and_at_the_login_screen() {
    let (stage, mut alice) = has_begun_three("named").await;
    let says = async |alice: &mut Person, words: &str| {
        alice.app.perform(Action::OpenSettings);
        alice
            .until("the answer", |app| app.queued.is_answered())
            .await;
        let losses = alice.app.logout_losses().unwrap_or_default();
        assert!(losses.contains(words), "{losses}");
        alice.app.modal = None;
    };
    says(&mut alice, "3 drafts are not sent yet").await;
    alice.has_drafted(OTHER, ELSEWHERE).await;
    says(&mut alice, "3 drafts are not sent yet").await;
    alice.sends().await;
    alice.until("it to go out", |_| stage.has(ELSEWHERE)).await;
    says(&mut alice, "2 drafts are not sent yet").await;
    alice.types("one more");
    says(&mut alice, "3 drafts are not sent yet").await;

    *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
    alice.worker.send(MatrixCmd::NudgeSync);
    for start in 0..2 {
        alice.until("the login screen", at_the_login).await;
        alice
            .until("the answer", |app| app.queued.is_answered())
            .await;
        let says = alice.app.logout_offer();
        assert!(
            says.contains("3 drafts are not sent yet"),
            "{start}: {says}"
        );
        alice.quits().await;
        alice = Person::starts(&stage.root);
    }
    alice.quits().await;
}

/// What was typed or deleted just as the session ended is so after the next login, though the
/// store had not heard of it, and though the app was closed at the login screen without a
/// drafts file.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_words_before_the_end_are_the_ones_that_come_back() {
    let (stage, mut alice) = has_begun_three("last-words").await;
    alice.has_drafted(OTHER, ELSEWHERE).await;
    alice.has_drafted(ROOM, BEGUN).await;
    alice.app.after_a_pause();
    *stage.turns.ended.lock().unwrap() = Some(Ended::ForGood);
    alice.opens(OTHER);
    alice.types(", and more");
    alice.opens(ROOM);
    alice.app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(alice.app.composer.text(), "");
    alice.is_logged_out(&stage).await;
    alice.quits().await;

    let mut alice = Person::starts(&stage.root);
    alice.until("the login screen", at_the_login).await;
    alice.logs_in(&stage.server).await;
    alice
        .has_drafted(OTHER, &format!("{ELSEWHERE}, and more"))
        .await;
    alice.quits().await;
    let mut left = drafts_at(&stage.root).await;
    left.sort();
    let mut stays = all_three();
    stays.retain(|(place, _)| *place != (ROOM.to_owned(), None));
    for (place, text) in &mut stays {
        if *place == (OTHER.to_owned(), None) {
            text.push_str(", and more");
        }
    }
    stays.sort();
    assert_eq!(left, stays, "one was deleted");
}

/// As the session ends the app lets go of the drafts that its store has, and of no other: where
/// nothing could be written that says so, nobody would bring them back from there. After that the
/// app has them itself, as ever.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_keeps_its_drafts_where_the_end_could_not_be_recorded() {
    for ended in [Ended::ForGood, Ended::Softly] {
        for damaged in [false, true] {
            let (stage, mut alice) = has_begun_three("not-recorded").await;
            alice.has_drafted(OTHER, ELSEWHERE).await;
            alice.has_drafted(ROOM, BEGUN).await;
            alice.app.after_a_pause();
            alice.types(", and more");
            if damaged {
                let file = worker_paths(&stage.root, "app").session_file();
                std::fs::remove_file(&file).unwrap();
                // (Nor can one be written there.)
                std::fs::create_dir(&file).unwrap();
            }
            *stage.turns.ended.lock().unwrap() = Some(ended);
            alice.worker.send(MatrixCmd::NudgeSync);
            alice.until("the login screen", at_the_login).await;
            // Until it stops the worker says what became of the drafts.
            alice.worker.send(MatrixCmd::Shutdown);
            while let Some(event) = alice.events.recv().await {
                alice.takes(event);
            }
            let me = alice.app.user_id.clone();
            let here = alice
                .app
                .drafts_here(me.as_deref().or(Some("@alice:localhost")));
            let its = here.iter().filter(|(_, is_one)| *is_one);
            let mut its: Vec<&str> = its.map(|((room, _), _)| room.as_str()).collect();
            its.sort_unstable();
            // (The store stays for a login again: then the app keeps what that lacks.)
            let kept: &[&str] = match (damaged, ended) {
                (false, _) => &[],
                (true, Ended::ForGood) => &[OTHER, ROOM],
                (true, Ended::Softly) => &[ROOM],
            };
            assert_eq!(its, kept, "{damaged}");
        }
    }
}

/// The passphrase of an old store is where its session file says: in the file, or in the
/// keyring. While that is locked, the store cannot be read, which is not the same as if nothing
/// waited there: another start looks again.
#[tokio::test]
async fn the_queue_of_an_old_store_opens_with_the_passphrase_of_that_store() {
    for mode in [SecretStoreMode::File, SecretStoreMode::Keyring] {
        let paths = temp_paths("queue-passphrase");
        let mut keyring = TestKeyring::default();
        for _ in 0..2 {
            let options = WorkerOptions::agent(mode);
            let client = logged_in("DEV1").await;
            let active = commit_fresh_session(&paths, client, &options, &keyring).await;
            end(&paths, active.unwrap()).await;
        }
        assert!(left_queues(&paths, "@bob:localhost").await.is_empty());
        let queues = left_queues(&paths, "@alice:localhost").await;
        let [left] = &queues[..] else {
            panic!("one store was set aside: {}", queues.len());
        };
        assert_eq!(left.name, "DEV1/store.previous.1");
        // (Nothing says that it ended in this build.)
        assert!(!left.ended_here);
        let queue = open_queue_with(left, &keyring).await.unwrap().unwrap();
        queue.close().await.unwrap();
        drop(queue);

        // Its folder cannot be looked into: something may wait there. (Gone, nothing does.)
        let (store, aside) = (left.files.store_dir(), paths.data_dir.join("aside"));
        std::fs::rename(&store, &aside).unwrap();
        assert!(open_queue_with(left, &keyring).await.unwrap().is_none());
        std::fs::write(&store, "").unwrap();
        assert!(open_queue_with(left, &keyring).await.is_err());
        std::fs::remove_file(&store).unwrap();
        std::fs::rename(&aside, &store).unwrap();

        keyring.locked = true;
        let locked = open_queue_with(left, &keyring).await;
        assert_eq!(locked.is_ok(), mode == SecretStoreMode::File);
        drop(locked);

        assert!(mark_queue_taken(left).await);
        assert!(left_queues(&paths, "@alice:localhost").await.is_empty());
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

/// A store that was moved back by hand, and whose session goes on, takes new messages: the mark
/// goes, so that they come back, too, should that session end for good.
#[tokio::test]
async fn the_mark_goes_when_the_session_of_an_old_store_runs_again() {
    let paths = temp_paths("queue-mark-goes");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let client = logged_in("DEV1").await;
    let active = commit_fresh_session(&paths, client, &options, &keyring).await;
    end(&paths, active.unwrap()).await;
    write_field(
        &DISK,
        &paths.session_file(),
        "queue_taken",
        Some(true.into()),
    )
    .unwrap();
    let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await else {
        panic!("the session does not open");
    };
    end(&paths, active).await;
    assert_eq!(read_saved(&DISK, &paths).unwrap().queue_taken, None);
    mark_ended(&DISK, &paths, None);
    assert_eq!(read_saved(&DISK, &paths).unwrap().queue_taken, Some(false));
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The drafts of an old store come back too if this build saw its session end. A login again
/// that keeps the device makes it a running session: nothing says so any more, for an older
/// build may be the one that sees it end.
#[tokio::test]
async fn a_store_gives_its_drafts_only_where_its_end_was_seen() {
    let paths = temp_paths("gives-drafts");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let gives = || read_saved(&DISK, &paths).unwrap().gives_drafts;
    let client = logged_in("DEV1").await;
    let active = commit_fresh_session(&paths, client, &options, &keyring).await;
    let active = active.unwrap();
    assert!(!gives());
    mark_soft_logout(&paths, &active).await.unwrap();
    assert!(gives());
    end(&paths, active).await;
    let RestoreOutcome::NeedReauth {
        passphrase,
        in_keyring,
        ..
    } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("the soft logout asks for no login again");
    };
    assert!(gives(), "it still waits for that");
    let again = commit_preserved_reauth(
        &paths,
        Login::of(&logged_in("DEV1").await).unwrap(),
        &passphrase,
        in_keyring,
        None,
        &options,
        &keyring,
        None,
        &Saving::default(),
    )
    .await;
    end(&paths, again.unwrap()).await;
    assert!(!gives(), "it goes on");

    // Set aside by the next login: once as it is, and once ended.
    for (ended, device, gives) in [
        (None, "DEV2", vec![false]),
        (Some("DEV2"), "DEV3", vec![false, true]),
    ] {
        if let Some(ended) = ended {
            mark_ended(&DISK, &paths, Some(logged_in_target(ended)));
        }
        let client = logged_in(device).await;
        let active = commit_fresh_session(&paths, client, &options, &keyring).await;
        end(&paths, active.unwrap()).await;
        let queues = left_queues(&paths, "@alice:localhost").await;
        let all: Vec<bool> = queues.iter().map(|left| left.gives_drafts).collect();
        assert_eq!(all, gives);
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
