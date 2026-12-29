//! A login that is stopped, or cut off by the end of the app, while it is being saved.

use std::collections::{BTreeMap, HashMap};
use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::Client;
use serde_json::json;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::closing::open_in;
use super::login_again::finish_reauth_tracked;
use super::new_login::{Login, commit_fresh_session, commit_fresh_session_tracked};
use super::on_disk;
use super::restore::restore_with;
use super::saved::{client_auth, read_saved, saved_key};
use super::tests::{DISK, TestKeyring, at_an_earlier_start, end, logged_in, temp_paths};
use crate::matrix::auth::RestoreOutcome;
use crate::matrix::keyring::{KeyringBackend, KeyringError, KeyringKey, SecretStoreMode};
use crate::matrix::saving::{Saving, Through, see_through};
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::{
    ActiveClientSlot, LoginNext, MatrixCmd, MatrixEvent, MatrixEventRx, Secret, Worker,
    WorkerOptions, matrix_event_channel,
};
use crate::paths::Paths;

pub(super) const LONG: Duration = Duration::from_secs(20);

/// A server that lets `fake::ME` in, as the device `NEW`.
async fn server() -> fake::Server {
    fake::Server::answering(
        json!({}),
        Box::new(|request| {
            (request.method == "POST" && request.path == "/_matrix/client/v3/login").then(|| {
                let session = json!({
                    "user_id": fake::ME,
                    "access_token": "token",
                    "device_id": "NEW",
                });
                Reply::Json(session.to_string())
            })
        }),
    )
    .await
}

fn password_login(server: &fake::Server) -> MatrixCmd {
    MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".to_owned(),
        password: Secret::new("alicepass".to_owned()),
    }
}

/// A worker of the profile, which does not run by itself.
pub(super) fn worker(paths: &Paths) -> (Worker, UnboundedSender<MatrixCmd>, MatrixEventRx) {
    let (commands, command_rx) = unbounded_channel();
    let (events, events_rx) = matrix_event_channel();
    let worker = Worker {
        paths: paths.clone(),
        options: WorkerOptions::agent(SecretStoreMode::File),
        commands: command_rx,
        events,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        client_slot: ActiveClientSlot::default(),
        ended: Default::default(),
    };
    (worker, commands, events_rx)
}

/// A profile with a session of before in it, closed; its device is `OLD`.
async fn profile_with_a_session(
    tag: &str,
    mode: SecretStoreMode,
    keyring: &impl KeyringBackend,
) -> Paths {
    let paths = temp_paths(tag);
    let options = WorkerOptions::agent(mode);
    at_an_earlier_start(async || {
        let old = commit_fresh_session(&paths, logged_in("OLD").await, &options, keyring)
            .await
            .unwrap();
        end(&paths, old).await;
    });
    paths
}

/// The device whose session the next start opens, if it opens one.
async fn next_start(
    paths: &Paths,
    mode: SecretStoreMode,
    keyring: &impl KeyringBackend,
) -> Option<String> {
    match restore_with(paths, &WorkerOptions::agent(mode), keyring).await {
        RestoreOutcome::Restored(active) => {
            let device = active.target.device_id.clone();
            end(paths, active).await;
            Some(device)
        }
        RestoreOutcome::NoSession => None,
        _ => panic!("the profile does not open"),
    }
}

pub(super) fn remove(paths: &Paths) {
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The session file of before, once a login has set it aside with its store.
fn set_aside(paths: &Paths) -> PathBuf {
    paths.data_dir.join("store.previous.1/session.json")
}

/// The worker waits for a login and is given one; once that has set the session of before
/// aside, and has not opened its own store yet, it is told `then`. With what it said.
async fn told_in_the_middle(
    paths: &Paths,
    server: &fake::Server,
    then: MatrixCmd,
) -> (Option<LoginNext>, MatrixEventRx) {
    let (mut worker, commands, events) = worker(paths);
    let mut then = Some(then);
    let mut waiting = pin!(worker.wait_for_login(None, None, None, Some(password_login(server))));
    let next = tokio::time::timeout(
        LONG,
        poll_fn(|cx| {
            if set_aside(paths).exists()
                && let Some(then) = then.take()
            {
                commands.send(then).unwrap();
            }
            waiting.as_mut().poll(cx)
        }),
    )
    .await
    .expect("the worker went on waiting for a login");
    assert!(then.is_none(), "it was never in the middle");
    (next, events)
}

/// A server that takes its time to let `fake::ME` in, as the device `NEW`.
async fn slow_server() -> fake::Server {
    fake::Server::answering(
        json!({}),
        Box::new(|request| {
            (request.method == "POST" && request.path.ends_with("/v3/login")).then(|| {
                let session = json!({
                    "user_id": fake::ME,
                    "access_token": "token",
                    "device_id": "NEW",
                });
                Reply::Late(session.to_string())
            })
        }),
    )
    .await
}

fn was_asked(server: &fake::Server, what: &str) -> bool {
    let path = format!("/_matrix/client/v3/{what}");
    let asked = server.requests();
    asked
        .iter()
        .any(|request| request.method == "POST" && request.path == path)
}

/// Ends once the server was asked for `what` (`login`, `logout`).
async fn asked(server: &fake::Server, what: &str) {
    let waiting = async {
        while !was_asked(server, what) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(LONG, waiting)
        .await
        .unwrap_or_else(|_| panic!("the server was never asked for {what}"));
}

/// Found on a phone: Esc right after the password was sent left a session without keys
/// among the account's, "Sign out any you do not recognise".
#[tokio::test(flavor = "multi_thread")]
async fn a_login_stopped_while_its_answer_is_on_its_way_is_logged_out_again() {
    let server = slow_server().await;
    let paths = temp_paths("stop-sent");
    let (mut worker, commands, _events) = worker(&paths);
    let mut waiting = pin!(worker.wait_for_login(None, None, None, Some(password_login(&server))));
    tokio::select! {
        _ = &mut waiting => panic!("the login ended by itself"),
        () = asked(&server, "login") => {}
    }
    commands.send(MatrixCmd::CancelLogin).unwrap();
    tokio::select! {
        _ = &mut waiting => panic!("the worker no longer waits for a login"),
        () = asked(&server, "logout") => {}
    }
    assert!(!paths.store_dir().exists());
    remove(&paths);
}

/// A login again as `NEW`, not saved in the end, for a session that was `renewed`'s:
/// whether the server is asked to log it out.
async fn logged_out_when_not_saved(renewed: Option<(&str, &str)>) -> bool {
    let server = server().await;
    let client = Client::builder()
        .homeserver_url(&server.url)
        .build()
        .await
        .unwrap();
    let saving = Saving::default();
    let request = crate::matrix::saving::password_login("alice", "alicepass", None, "test");
    let made = saving.ask(&client, renewed, request).await.unwrap();
    assert_eq!(
        (made.user_id.as_str(), made.device_id.as_str()),
        (fake::ME, "NEW")
    );
    assert!(!was_asked(&server, "logout"), "logged out while under way");
    drop(saving);
    if renewed.is_some_and(|(user, device)| device == "NEW" && user != "@bob:localhost") {
        // Long enough for the others.
        tokio::time::sleep(Duration::from_millis(500)).await;
    } else {
        asked(&server, "logout").await;
    }
    was_asked(&server, "logout")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_not_saved_is_logged_out_but_never_the_device_that_is_renewed() {
    assert!(logged_out_when_not_saved(None).await);
    assert!(logged_out_when_not_saved(Some((fake::ME, "OLD"))).await);
    assert!(logged_out_when_not_saved(Some(("@bob:localhost", "NEW"))).await);
    // Logging this one out would delete the device, and its keys with it.
    assert!(!logged_out_when_not_saved(Some((fake::ME, "NEW"))).await);
    assert!(!logged_out_when_not_saved(Some(("@ALICE:localhost", "NEW"))).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_is_saved_is_not_logged_out() {
    let server = server().await;
    let paths = temp_paths("saved-stays");
    let (mut worker, _commands, _events) = worker(&paths);
    let login = worker.wait_for_login(None, None, None, Some(password_login(&server)));
    let next = tokio::time::timeout(LONG, login).await.unwrap();
    let Some(LoginNext::Session(active, _)) = next else {
        panic!("no session came of the login");
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!was_asked(&server, "logout"));
    end(&paths, *active).await;
    remove(&paths);
}

const FILE: SecretStoreMode = SecretStoreMode::File;
const KEYRING: SecretStoreMode = SecretStoreMode::Keyring;

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_a_login_is_saved_comes_too_late_and_the_login_is_there() {
    let server = server().await;
    let none = TestKeyring::default();
    let paths = profile_with_a_session("stop-late", FILE, &none).await;
    let (next, mut events) = told_in_the_middle(&paths, &server, MatrixCmd::CancelLogin).await;
    let Some(LoginNext::Session(active, _)) = next else {
        panic!("no session came of the login");
    };
    end(&paths, *active).await;
    assert!(matches!(
        events.try_recv(),
        Ok(MatrixEvent::LoginTooLateToStop)
    ));
    assert_eq!(
        next_start(&paths, FILE, &none).await.as_deref(),
        Some("NEW")
    );
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_closes_while_a_login_is_saved_waits_for_it_and_closes_its_stores() {
    let server = server().await;
    let none = TestKeyring::default();
    let paths = profile_with_a_session("quit-late", FILE, &none).await;
    let (next, _events) = told_in_the_middle(&paths, &server, MatrixCmd::Shutdown).await;
    assert!(next.is_none(), "the worker went on");
    let store = paths.store_dir();
    assert_ne!(on_disk(move |disk| open_in(disk, &store)).await, Some(true));
    assert_eq!(
        next_start(&paths, FILE, &none).await.as_deref(),
        Some("NEW")
    );
    remove(&paths);
}

/// Which call of a keyring is the one that hangs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Read,
    Write,
}

/// A keyring that hangs once, at the next call of a kind, until it is let go. (A write is
/// in it by then, as one that was made and not confirmed.)
#[derive(Default)]
struct Hangs {
    keyring: TestKeyring,
    at: Mutex<Option<Call>>,
    hangs: Notify,
    go: Notify,
}

impl Hangs {
    fn next(&self, call: Call) {
        *self.at.lock().unwrap() = Some(call);
    }

    async fn called(&self, call: Call) {
        {
            let mut at = self.at.lock().unwrap();
            if *at != Some(call) {
                return;
            }
            *at = None;
        }
        self.hangs.notify_one();
        self.go.notified().await;
    }

    fn entries(&self) -> HashMap<KeyringKey, String> {
        self.keyring.entries.lock().unwrap().clone()
    }
}

impl KeyringBackend for Hangs {
    fn is_auto_allowed(&self) -> bool {
        self.keyring.is_auto_allowed()
    }

    async fn read(&self, key: &KeyringKey) -> std::result::Result<Option<String>, KeyringError> {
        self.called(Call::Read).await;
        self.keyring.read(key).await
    }

    async fn write(&self, key: &KeyringKey, secret: &str) -> std::result::Result<(), KeyringError> {
        self.keyring.write(key, secret).await?;
        self.called(Call::Write).await;
        Ok(())
    }

    async fn delete(&self, key: &KeyringKey) -> std::result::Result<(), KeyringError> {
        self.keyring.delete(key).await
    }
}

/// `login` as the worker runs it, with `beside` going on at the same time (it has the
/// app's end of both channels). An app that closes waits for `closing_most`.
pub(super) async fn beside<T>(
    login: impl Future<Output = Result<T>>,
    saving: &Saving,
    closing_most: Duration,
    beside: impl AsyncFnOnce(&UnboundedSender<MatrixCmd>, &mut MatrixEventRx),
) -> Through<T> {
    let (commands, mut command_rx) = unbounded_channel();
    let (events, mut events_rx) = matrix_event_channel();
    let (_urls, url_rx) = unbounded_channel();
    let mut options = WorkerOptions::agent(FILE);
    let (through, ()) = tokio::time::timeout(LONG, async {
        tokio::join!(
            see_through(
                login,
                saving,
                closing_most,
                url_rx,
                &mut command_rx,
                &events,
                &mut options,
            ),
            beside(&commands, &mut events_rx),
        )
    })
    .await
    .expect("the login went on");
    through
}

/// The worker says that it is too late to stop.
async fn too_late(events: &mut MatrixEventRx) {
    let said = events.recv().await;
    assert!(
        matches!(said, Some(MatrixEvent::LoginTooLateToStop)),
        "{said:?}"
    );
}

/// Every file below `dir`, with what is in it.
pub(super) fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let content = std::fs::read(&path).unwrap();
            found.insert(path, content);
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_at_a_keyring_that_hangs_while_a_login_is_saved_comes_too_late() {
    let keyring = Hangs::default();
    let paths = profile_with_a_session("stop-hangs", KEYRING, &keyring).await;
    keyring.next(Call::Write);
    let (options, saving) = (WorkerOptions::agent(KEYRING), Saving::default());
    let login = commit_fresh_session_tracked(
        &paths,
        Login::of(&logged_in("NEW").await).unwrap(),
        &options,
        &keyring,
        None,
        &saving,
    );
    let through = beside(login, &saving, LONG, async |commands, events| {
        keyring.hangs.notified().await;
        commands.send(MatrixCmd::CancelLogin).unwrap();
        too_late(events).await;
        // Another login meanwhile is not taken, nor kept for later: what was sent after
        // it is answered.
        commands
            .send(MatrixCmd::LoginBrowser {
                homeserver: "example.org".to_owned(),
            })
            .unwrap();
        commands.send(MatrixCmd::CancelLogin).unwrap();
        too_late(events).await;
        assert!(events.is_empty());
        keyring.go.notify_one();
    })
    .await;
    let Through::Ended(Ok(active)) = through else {
        panic!("the login was not finished");
    };
    end(&paths, active).await;
    let next = next_start(&paths, KEYRING, &keyring).await;
    assert_eq!(next.as_deref(), Some("NEW"));
    remove(&paths);
}

/// A store put aside by hand names the keyring entry the login takes over, and gets an
/// entry of its own first: that is the first change then.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_the_key_of_a_store_set_aside_is_kept_comes_too_late() {
    let keyring = Hangs::default();
    let paths = profile_with_a_session("stop-aside", KEYRING, &keyring).await;
    let passphrase = keyring.entries().into_values().next().unwrap();
    let aside = paths.data_dir.join("store.previous.1");
    std::fs::create_dir(&aside).unwrap();
    std::fs::rename(paths.store_dir(), aside.join("store")).unwrap();
    std::fs::rename(paths.session_file(), set_aside(&paths)).unwrap();
    keyring.next(Call::Write);
    let (options, saving) = (WorkerOptions::agent(KEYRING), Saving::default());
    let login = commit_fresh_session_tracked(
        &paths,
        Login::of(&logged_in("OLD").await).unwrap(),
        &options,
        &keyring,
        None,
        &saving,
    );
    let through = beside(login, &saving, LONG, async |commands, events| {
        keyring.hangs.notified().await;
        commands.send(MatrixCmd::CancelLogin).unwrap();
        too_late(events).await;
        keyring.go.notify_one();
    })
    .await;
    let Through::Ended(Ok(active)) = through else {
        panic!("the login was not finished");
    };
    end(&paths, active).await;
    // The store set aside names an entry of its own, with its passphrase.
    let files = Paths {
        data_dir: aside,
        ..paths.clone()
    };
    let key = saved_key(&read_saved(&DISK, &files).unwrap(), &paths.profile);
    assert_ne!(key.profile, paths.profile);
    assert_eq!(keyring.entries().get(&key), Some(&passphrase));
    remove(&paths);
}

/// The session the server ended, whose passphrase moves into the keyring with the login
/// again: a stop in the middle comes too late there as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_a_login_again_is_saved_comes_too_late() {
    let keyring = Hangs::default();
    let paths = profile_with_a_session("stop-again", FILE, &keyring).await;
    let passphrase = read_saved(&DISK, &paths).unwrap().passphrase.unwrap();
    let again = logged_in("OLD").await;
    let (_, _, target) = client_auth(&again).unwrap();
    keyring.next(Call::Write);
    let (options, saving) = (WorkerOptions::agent(KEYRING), Saving::default());
    let login = finish_reauth_tracked(
        &paths,
        Login::of(&again).unwrap(),
        &target,
        &passphrase,
        false,
        None,
        &options,
        &keyring,
        None,
        &saving,
    );
    let through = beside(login, &saving, LONG, async |commands, events| {
        keyring.hangs.notified().await;
        commands.send(MatrixCmd::CancelLogin).unwrap();
        too_late(events).await;
        keyring.go.notify_one();
    })
    .await;
    let Through::Ended(Ok(outcome)) = through else {
        panic!("the login again was not finished");
    };
    assert!(outcome.kept_device && outcome.session.in_keyring);
    end(&paths, outcome.session).await;
    assert!(read_saved(&DISK, &paths).unwrap().passphrase.is_none());
    let next = next_start(&paths, KEYRING, &keyring).await;
    assert_eq!(next.as_deref(), Some("OLD"));
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_closes_waits_for_a_login_at_a_keyring_that_answers_late() {
    let keyring = Hangs::default();
    let paths = profile_with_a_session("quit-hangs", KEYRING, &keyring).await;
    keyring.next(Call::Write);
    let (options, saving) = (WorkerOptions::agent(KEYRING), Saving::default());
    let login = commit_fresh_session_tracked(
        &paths,
        Login::of(&logged_in("NEW").await).unwrap(),
        &options,
        &keyring,
        None,
        &saving,
    );
    let through = beside(login, &saving, LONG, async |commands, _| {
        keyring.hangs.notified().await;
        commands.send(MatrixCmd::Shutdown).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        keyring.go.notify_one();
    })
    .await;
    let Through::Closing(Some(active)) = through else {
        panic!("the login was not finished");
    };
    end(&paths, active).await;
    let next = next_start(&paths, KEYRING, &keyring).await;
    assert_eq!(next.as_deref(), Some("NEW"));
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_closes_does_not_wait_for_ever_for_a_login_to_be_saved() {
    let keyring = Hangs::default();
    let paths = profile_with_a_session("quit-limit", KEYRING, &keyring).await;
    keyring.next(Call::Write);
    let (options, saving) = (WorkerOptions::agent(KEYRING), Saving::default());
    let login = commit_fresh_session_tracked(
        &paths,
        Login::of(&logged_in("NEW").await).unwrap(),
        &options,
        &keyring,
        None,
        &saving,
    );
    let most = Duration::from_millis(200);
    let started = std::time::Instant::now();
    let through = beside(login, &saving, most, async |commands, _| {
        keyring.hangs.notified().await;
        commands.send(MatrixCmd::Shutdown).unwrap();
    })
    .await;
    assert!(matches!(through, Through::Closing(None)));
    assert!(started.elapsed() >= most);
    // The store of before had not moved yet.
    let next = next_start(&paths, KEYRING, &keyring).await;
    assert_eq!(next.as_deref(), Some("OLD"));
    remove(&paths);
}

/// Another tab took the session over, or the page broke: this one ends now, whatever it
/// was doing, also when it was closing already.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_lost_the_session_does_not_wait_for_a_login_being_saved() {
    for closing in [false, true] {
        let saving = Saving::default();
        saving.begins();
        let login = std::future::pending::<Result<()>>();
        let through = beside(login, &saving, 2 * LONG, async |commands, _| {
            if closing {
                commands.send(MatrixCmd::Shutdown).unwrap();
            }
            commands.send(MatrixCmd::Abandon).unwrap();
        })
        .await;
        assert!(matches!(through, Through::Closing(None)), "{closing}");
    }
}

/// The same device logs in once more, and the keyring hangs at the passphrase of the
/// store that is to be set aside: that is only read, so nothing has changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_before_a_login_is_saved_leaves_everything_as_it_was() {
    for stop in [MatrixCmd::CancelLogin, MatrixCmd::Shutdown] {
        let quits = matches!(stop, MatrixCmd::Shutdown);
        let keyring = Hangs::default();
        let paths = profile_with_a_session("stop-early", KEYRING, &keyring).await;
        let before = (files(&paths.data_dir), keyring.entries());
        keyring.next(Call::Read);
        let (options, saving) = (WorkerOptions::agent(KEYRING), Saving::default());
        let login = commit_fresh_session_tracked(
            &paths,
            Login::of(&logged_in("OLD").await).unwrap(),
            &options,
            &keyring,
            None,
            &saving,
        );
        let through = beside(login, &saving, LONG, async |commands, events| {
            keyring.hangs.notified().await;
            commands.send(stop).unwrap();
            assert!(events.is_empty());
        })
        .await;
        match through {
            Through::Stopped => assert!(!quits),
            Through::Closing(None) => assert!(quits),
            _ => panic!("the login was finished"),
        }
        assert!((files(&paths.data_dir), keyring.entries()) == before);
        let next = next_start(&paths, KEYRING, &keyring).await;
        assert_eq!(next.as_deref(), Some("OLD"));
        remove(&paths);
    }
}
