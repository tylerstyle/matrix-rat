//! What becomes of the session a server has made for a login that is not kept here.

use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::Notify;

use super::https_tests::{LOGIN, TOKEN, WHOAMI, approve_page, asked, with_browser_login};
use super::stop_tests::{LONG, beside, files, remove, worker};
use super::tests::{end, temp_paths};
use super::*;
use crate::matrix::saving::Through;
use crate::matrix::spaces::fake::{self, Reply, Request};
use crate::matrix::{LoginNext, MatrixCmd, MatrixEventRx, Secret};

const LOGOUT: &str = "/_matrix/client/v3/logout";
const REVOKE: &str = "/oauth/revoke";
const BOB: &str = "@bob:localhost";
const LOGGED_OUT: &str = " The login was not kept: its new session was logged out again.";
const LEFT: &str = " The login was not kept, and its new session could not be logged out again: it \
     may be left in your account's list of devices. Sign it out from another device.";

/// What the server does with a login by password and with one by the browser.
#[derive(Default)]
struct Does {
    /// Who logs in; `fake::ME` without.
    user: Mutex<Option<&'static str>>,
    /// The device a login by password gets, whatever it asks for.
    device: Mutex<Option<&'static str>>,
    /// It refuses to log out.
    keeps: AtomicBool,
    /// It does not say who logged in by the browser.
    silent: AtomicBool,
    /// Its tokens take a moment.
    slow: AtomicBool,
}

impl Does {
    fn answer(&self, request: &Request) -> Option<Reply> {
        let user = self.user.lock().unwrap().unwrap_or(fake::ME);
        let on = |what: &AtomicBool| what.load(Ordering::SeqCst);
        let refused = || {
            let body = json!({ "errcode": "M_FORBIDDEN", "error": "x" });
            Reply::Status(403, body.to_string())
        };
        match request.path.as_str() {
            LOGIN => {
                let asked: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let device = *self.device.lock().unwrap();
                let session = json!({
                    "user_id": user,
                    "access_token": "token",
                    "device_id": device.or(asked["device_id"].as_str()).unwrap_or("NEW"),
                });
                Some(Reply::Json(session.to_string()))
            }
            TOKEN => {
                let tokens = json!({
                    "access_token": "token",
                    "refresh_token": "refresh-secret",
                    "token_type": "Bearer",
                    "expires_in": 300,
                });
                let tokens = tokens.to_string();
                Some(if on(&self.slow) {
                    Reply::Late(tokens)
                } else {
                    Reply::Json(tokens)
                })
            }
            WHOAMI if on(&self.silent) => Some(refused()),
            WHOAMI => Some(Reply::Json(json!({ "user_id": user }).to_string())),
            LOGOUT | REVOKE if on(&self.keeps) => Some(refused()),
            _ => None,
        }
    }
}

async fn server() -> (fake::Server, Arc<Does>) {
    let does = Arc::new(Does::default());
    let answers = does.clone();
    let (server, base) = with_browser_login(None, move |request| answers.answer(request)).await;
    base.set(server.url.clone()).unwrap();
    (server, does)
}

const KINDS: [ReauthKind; 2] = [ReauthKind::Password, ReauthKind::Browser];

fn login(kind: ReauthKind, server: &fake::Server) -> MatrixCmd {
    let homeserver = server.url.clone();
    match kind {
        ReauthKind::Password => MatrixCmd::LoginPassword {
            homeserver,
            username: "alice".to_owned(),
            password: Secret::new("alicepass".to_owned()),
        },
        ReauthKind::Browser => MatrixCmd::LoginBrowser { homeserver },
    }
}

fn again(kind: ReauthKind) -> MatrixCmd {
    match kind {
        ReauthKind::Password => MatrixCmd::ReauthPassword {
            password: Secret::new("alicepass".to_owned()),
        },
        ReauthKind::Browser => MatrixCmd::ReauthBrowser,
    }
}

/// What the worker knows of a session that waits for a login again.
type Waits = (ReauthTarget, String, bool, Option<String>);

/// How `command` ends for a worker of the profile: with the text of the login screen, or
/// with the session it opened and what it says of it. The user approves in the browser.
async fn ends(
    paths: &Paths,
    waits: Option<Waits>,
    command: MatrixCmd,
) -> std::result::Result<(ActiveSession, Option<String>), String> {
    let (mut worker, _commands, mut events) = worker(paths);
    let ending = async {
        let mut waiting = pin!(worker.wait_for_login(waits, None, None, Some(command)));
        tokio::select! {
            next = &mut waiting => match next {
                Some(LoginNext::Session(active, notice)) => Ok((*active, notice)),
                _ => panic!("the worker no longer waits for a login"),
            },
            said = failure(&mut events) => Err(said),
        }
    };
    tokio::time::timeout(LONG, ending)
        .await
        .expect("the login went on")
}

async fn failure(events: &mut MatrixEventRx) -> String {
    loop {
        match events.recv().await {
            Some(MatrixEvent::BrowserLoginUrl(page)) => approve_page(&page).await,
            Some(MatrixEvent::LoginFailed(said)) => return said,
            other => panic!("not of a login: {other:?}"),
        }
    }
}

/// A profile whose session, of the device `OLD` for one by password, waits for a login
/// again.
async fn profile(
    tag: &str,
    kind: ReauthKind,
    server: &fake::Server,
    does: &Does,
) -> (Paths, Waits) {
    let paths = temp_paths(tag);
    *does.device.lock().unwrap() = Some("OLD");
    let (active, _) = ends(&paths, None, login(kind, server)).await.unwrap();
    *does.device.lock().unwrap() = None;
    let waits = (
        active.target.clone(),
        active.passphrase.clone(),
        false,
        None,
    );
    assert_eq!(waits.0.kind, kind);
    end(&paths, active).await;
    (paths, waits)
}

/// The server was asked once to end the login, the way its kind has it.
fn logged_out_once(kind: ReauthKind, server: &fake::Server) {
    let (logouts, revoked) = (asked(server, LOGOUT), asked(server, REVOKE));
    match kind {
        ReauthKind::Password => assert_eq!((logouts.len(), revoked.len()), (1, 0)),
        ReauthKind::Browser => {
            assert_eq!((logouts.len(), revoked.len()), (0, 1));
            let form: Vec<(String, String)> = url::form_urlencoded::parse(revoked[0].as_bytes())
                .into_owned()
                .collect();
            let sent = |name: &str, value: &str| {
                let pair = (name.to_owned(), value.to_owned());
                assert!(form.contains(&pair), "{name}");
            };
            sent("token", "refresh-secret");
            sent("token_type_hint", "refresh_token");
            sent("client_id", "rat");
        }
    }
}

fn not_logged_out(server: &fake::Server) {
    assert!(asked(server, LOGOUT).is_empty() && asked(server, REVOKE).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_cannot_be_saved_is_logged_out_again_and_the_user_is_told() {
    for kind in KINDS {
        for keeps in [false, true] {
            let (server, does) = server().await;
            does.keeps.store(keeps, Ordering::SeqCst);
            let paths = temp_paths("not-kept");
            // Where the session file goes: the last step of a login fails.
            std::fs::create_dir_all(paths.session_file().join("in-the-way")).unwrap();
            let Err(said) = ends(&paths, None, login(kind, &server)).await else {
                panic!("it was saved");
            };
            assert!(said.starts_with("could not write "), "{said}");
            let then = if keeps { LEFT } else { LOGGED_OUT };
            assert!(said.ends_with(&format!(").{then}")), "{said}");
            logged_out_once(kind, &server);
            remove(&paths);
        }
    }
}

/// Its device has its keys here and is the account's already: it stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_again_that_cannot_be_saved_never_logs_its_own_device_out() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: as root every folder takes new files");
        return;
    }
    for kind in KINDS {
        let (server, does) = server().await;
        let (paths, waits) = profile("not-kept-own", kind, &server, &does).await;
        let mode = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&paths.data_dir, mode).unwrap();
        };
        mode(0o500);
        let ended = ends(&paths, Some(waits), again(kind)).await;
        mode(0o700);
        let Err(said) = ended else {
            panic!("it was saved");
        };
        assert!(said.starts_with("could not write "), "{said}");
        assert!(!said.contains("not kept"), "{said}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        not_logged_out(&server);
        remove(&paths);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_again_as_another_account_is_refused_and_changes_nothing() {
    for kind in KINDS {
        for keeps in [false, true] {
            let (server, does) = server().await;
            let (paths, waits) = profile("other-account", kind, &server, &does).await;
            let before = files(&paths.data_dir);
            *does.user.lock().unwrap() = Some(BOB);
            does.keeps.store(keeps, Ordering::SeqCst);
            let Err(said) = ends(&paths, Some(waits.clone()), again(kind)).await else {
                panic!("another account took the profile");
            };
            let then = if keeps { LEFT } else { LOGGED_OUT };
            let why = "You logged in as @bob:localhost, but this session is \
                 @alice:localhost's. Log in as that account (if your browser picks the \
                 other, sign out there first), or choose \"Log out\" to use another one.";
            assert_eq!(said, format!("{why}{then}"));
            logged_out_once(kind, &server);
            assert!(files(&paths.data_dir) == before, "the profile changed");

            // The right one gets in then, with the store it has.
            *does.user.lock().unwrap() = None;
            let (active, notice) = ends(&paths, Some(waits.clone()), again(kind))
                .await
                .unwrap();
            assert_eq!(notice, None);
            assert!(active.target == waits.0);
            assert!(active.passphrase == waits.1);
            end(&paths, active).await;
            logged_out_once(kind, &server);
            remove(&paths);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_again_as_a_new_device_of_the_account_is_kept_with_a_new_store() {
    let (server, does) = server().await;
    let kind = ReauthKind::Password;
    let (paths, waits) = profile("new-device", kind, &server, &does).await;
    *does.device.lock().unwrap() = Some("NEWER");
    let (active, notice) = ends(&paths, Some(waits), again(kind)).await.unwrap();
    assert_eq!(
        notice.as_deref(),
        Some("Server issued a new device ID; started a fresh local store.")
    );
    assert_eq!(active.target.device_id, "NEWER");
    assert!(paths.data_dir.join("store.previous.1/store").is_dir());
    end(&paths, active).await;
    not_logged_out(&server);
    remove(&paths);
}

/// The server gave the tokens, and then would not say whose they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_login_nobody_confirms_is_logged_out_unless_it_may_be_the_old_device() {
    let (server, does) = server().await;
    let kind = ReauthKind::Browser;
    let (paths, waits) = profile("not-confirmed", kind, &server, &does).await;
    does.silent.store(true, Ordering::SeqCst);
    let Err(said) = ends(&paths, Some(waits), again(kind)).await else {
        panic!("nobody said who logged in");
    };
    assert!(said.starts_with("login was refused: "), "{said}");
    assert!(!said.contains("not kept"), "{said}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    not_logged_out(&server);

    let Err(said) = ends(&paths, None, login(kind, &server)).await else {
        panic!("nobody said who logged in");
    };
    assert!(said.starts_with("login was refused: "), "{said}");
    assert!(said.ends_with(LOGGED_OUT), "{said}");
    logged_out_once(kind, &server);
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_login_stopped_while_its_tokens_are_on_their_way_is_logged_out_again() {
    let (server, does) = server().await;
    does.slow.store(true, Ordering::SeqCst);
    let paths = temp_paths("stop-tokens");
    let (mut worker, commands, mut events) = worker(&paths);
    let command = login(ReauthKind::Browser, &server);
    let mut waiting = pin!(worker.wait_for_login(None, None, None, Some(command)));
    let once_asked = async |path: &str| {
        while asked(&server, path).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let stopping = async {
        let Some(MatrixEvent::BrowserLoginUrl(page)) = events.recv().await else {
            panic!("no page is opened");
        };
        approve_page(&page).await;
        once_asked(TOKEN).await;
        commands.send(MatrixCmd::CancelLogin).unwrap();
        once_asked(REVOKE).await;
    };
    tokio::select! {
        _ = &mut waiting => panic!("the worker no longer waits for a login"),
        stopped = tokio::time::timeout(LONG, stopping) => stopped.expect("it is not logged out"),
    }
    logged_out_once(ReauthKind::Browser, &server);
    assert!(!paths.session_file().exists());
    remove(&paths);
}

/// The app closes while a login that failed is logged out: it waits for that, but not for
/// longer than for one that is saved.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_closes_waits_a_moment_for_the_logout_of_a_login_that_failed() {
    for answers in [true, false] {
        let saving = Saving::default();
        let (hangs, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let gone = Arc::new(AtomicBool::new(false));
        let undo = {
            let (hangs, go, gone) = (hangs.clone(), go.clone(), gone.clone());
            async move {
                hangs.notify_one();
                go.notified().await;
                gone.store(true, Ordering::SeqCst);
                Some(Left::Nothing)
            }
        };
        let login = async {
            saving.see(async { Ok(()) }, undo).await?;
            Err::<(), _>(anyhow!("could not be saved"))
        };
        let most = if answers {
            LONG
        } else {
            Duration::from_millis(200)
        };
        let through = beside(login, &saving, most, async |commands, _| {
            hangs.notified().await;
            commands.send(MatrixCmd::Shutdown).unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            if answers {
                go.notify_one();
            }
        })
        .await;
        assert!(matches!(through, Through::Closing(None)));
        assert_eq!(gone.load(Ordering::SeqCst), answers);
    }
}

/// With names as long as they may be, on a phone and in the smallest terminal: all of it
/// is there to read, and "Log out" with it.
#[test]
fn what_is_said_of_another_account_fits_a_phone_and_a_small_terminal() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    // Without the breaks and the frame between them.
    let letters = |text: &str| -> String { text.chars().filter(|c| c.is_alphanumeric()).collect() };
    let long = |letter: &str| format!("@{}:example.org", letter.repeat(240));
    for (expected, actual) in [
        (
            "@alice:example.org".to_owned(),
            "@bob:example.org".to_owned(),
        ),
        (long("a"), long("b")),
    ] {
        let why = super::super::auth::other_account(&expected, &actual);
        for kind in KINDS {
            for (width, height) in [(36, 23), (80, 24)] {
                let mut app = crate::app::App::demo();
                let target = ReauthTarget {
                    homeserver: "https://matrix.example.org".into(),
                    user_id: expected.clone(),
                    device_id: "OLD".into(),
                    kind,
                    client_id: None,
                };
                let form = crate::modal::LoginForm::reauth(target, format!("{why}{LEFT}"));
                app.modal = Some(crate::modal::Modal::Login(form));
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let cells = terminal.backend().buffer().content().iter();
                let screen: String = cells.map(|cell| cell.symbol()).collect();
                for part in ["You logged in as", "Sign it out from another device"] {
                    assert!(
                        letters(&screen).contains(&letters(part)),
                        "{width}x{height}: {screen}"
                    );
                }
                assert!(screen.contains(" Log out "), "{width}x{height}: {screen}");
            }
        }
    }
}
