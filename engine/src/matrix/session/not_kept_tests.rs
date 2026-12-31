//! What becomes of the session a server has made for a login that is not kept here.

use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::json;
use tokio::sync::Notify;

use super::https_tests::{LOGIN, TOKEN, WHOAMI, approve_page, asked, with_browser_login};
use super::stop_tests::{LONG, beside, files, remove, worker};
use super::tests::{at_an_earlier_start, end, temp_paths};
use crate::matrix::auth::{
    ActiveSession, ReauthKind, ReauthTarget, other_account, other_account_without_session,
    shown_account,
};
use crate::matrix::saving::{NotKept, Saving, Through};
use crate::matrix::spaces::fake::{self, Reply, Request};
use crate::matrix::{Left, LoginNext, MatrixCmd, MatrixEvent, MatrixEventRx, Secret};
use crate::paths::Paths;

const LOGOUT: &str = "/_matrix/client/v3/logout";
const REVOKE: &str = "/oauth/revoke";
const OWN_DATA: &str = "/account_data/";
const BOB: &str = "@bob:localhost";
const LOGGED_OUT: &str = " The login was not kept: its new session was logged out again.";

/// Said of a session of `account` that could not be logged out.
fn left(account: &str) -> String {
    format!(
        " The login was not kept, but its new session may be left in the list of devices of \
         {account}: sign it out there."
    )
}

fn then(keeps: bool, account: &str) -> String {
    if keeps {
        left(account)
    } else {
        LOGGED_OUT.to_owned()
    }
}

/// What the server does with a login by password and with one by the browser.
#[derive(Default)]
struct Does {
    /// Who logs in; `fake::ME` without.
    user: Mutex<Option<&'static str>>,
    /// The device a login gets, whatever it asks for.
    device: Mutex<Option<&'static str>>,
    /// The device the last login by the browser asked for.
    asked: Mutex<Option<String>>,
    /// It refuses to log out.
    keeps: AtomicBool,
    /// The connection ends before it answers a login.
    cuts: AtomicBool,
    /// It does not say who logged in by the browser.
    silent: AtomicBool,
    /// It does not say as which device.
    unnamed: AtomicBool,
    /// What it answers instead once it has said who logged in by the browser.
    then: Mutex<Option<fn() -> Reply>>,
    /// It has said so.
    said: AtomicBool,
    /// Its answer to a login takes a moment.
    slow: AtomicBool,
    /// So does its next one about the account's own data.
    ponders: AtomicBool,
    /// What ends with this is answered with a status and a code only.
    fails: Mutex<Option<(&'static str, u16, &'static str)>>,
}

impl Does {
    fn then(&self) -> Option<fn() -> Reply> {
        *self.then.lock().unwrap()
    }

    fn answer(&self, request: &Request) -> Option<Reply> {
        let user = self.user.lock().unwrap().unwrap_or(fake::ME);
        let on = |what: &AtomicBool| what.load(Ordering::SeqCst);
        let refused = || {
            let body = json!({ "errcode": "M_FORBIDDEN", "error": "x" });
            Reply::Status(403, body.to_string())
        };
        let in_time = |session| {
            if on(&self.slow) {
                Reply::Late(session)
            } else {
                Reply::Json(session)
            }
        };
        if let Some((path, status, code)) = *self.fails.lock().unwrap()
            && request.path.ends_with(path)
        {
            let body = json!({ "errcode": code, "error": "" });
            return Some(Reply::Status(status, body.to_string()));
        }
        match request.path.as_str() {
            LOGIN | TOKEN if on(&self.cuts) => Some(Reply::Cut),
            LOGIN => {
                let asked: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let device = *self.device.lock().unwrap();
                let session = json!({
                    "user_id": user,
                    "access_token": "token",
                    "device_id": device.or(asked["device_id"].as_str()).unwrap_or("NEW"),
                });
                Some(in_time(session.to_string()))
            }
            TOKEN => {
                let mut form = url::form_urlencoded::parse(request.body.as_bytes());
                let code = form.find_map(|(name, code)| (name == "code").then_some(code));
                let device =
                    code.and_then(|code| code.strip_prefix("approved-").map(str::to_owned));
                *self.asked.lock().unwrap() = device;
                self.said.store(false, Ordering::SeqCst);
                let tokens = json!({
                    "access_token": "token",
                    "refresh_token": "refresh-secret",
                    "token_type": "Bearer",
                    "expires_in": 300,
                });
                Some(in_time(tokens.to_string()))
            }
            WHOAMI if on(&self.silent) => Some(refused()),
            WHOAMI if self.said.swap(true, Ordering::SeqCst) && self.then().is_some() => {
                self.then().map(|then| then())
            }
            WHOAMI if on(&self.unnamed) => {
                Some(Reply::Json(json!({ "user_id": user }).to_string()))
            }
            WHOAMI => {
                let asked = self.asked.lock().unwrap().clone();
                let device = self.device.lock().unwrap().map(str::to_owned).or(asked);
                let who = json!({ "user_id": user, "device_id": device });
                Some(Reply::Json(who.to_string()))
            }
            LOGOUT | REVOKE if on(&self.keeps) => Some(refused()),
            path if path.contains(OWN_DATA) && self.ponders.swap(false, Ordering::SeqCst) => {
                Some(Reply::Late("{}".to_owned()))
            }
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
    login_at(kind, server.url.clone())
}

fn login_at(kind: ReauthKind, homeserver: String) -> MatrixCmd {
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

/// A profile whose session, of the device `OLD` for one by password and of the one asked
/// for else, waits for a login again.
async fn profile(
    tag: &str,
    kind: ReauthKind,
    server: &fake::Server,
    does: &Does,
) -> (Paths, Waits) {
    let paths = temp_paths(tag);
    *does.device.lock().unwrap() = (kind == ReauthKind::Password).then_some("OLD");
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

/// Nothing goes to the server any more once it was asked to end the login; and a login by
/// password that is not used asks nothing else at all.
async fn asks_nothing_more(kind: ReauthKind, server: &fake::Server) {
    tokio::time::sleep(Duration::from_millis(800)).await;
    let (began, ended) = match kind {
        ReauthKind::Password => (LOGIN, LOGOUT),
        ReauthKind::Browser => (REVOKE, REVOKE),
    };
    let paths: Vec<_> = server.requests().into_iter().map(|r| r.path).collect();
    let began = paths.iter().rposition(|path| path == began).unwrap();
    let after: Vec<_> = paths[began + 1..].iter().filter(|p| *p != ended).collect();
    assert!(after.is_empty(), "{after:?}");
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
            let then = then(keeps, fake::ME);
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
            let (paths, waits) =
                at_an_earlier_start(async || profile("other-account", kind, &server, &does).await);
            let before = files(&paths.data_dir);
            *does.user.lock().unwrap() = Some(BOB);
            does.keeps.store(keeps, Ordering::SeqCst);
            does.ponders.store(true, Ordering::SeqCst);
            let Err(said) = ends(&paths, Some(waits.clone()), again(kind)).await else {
                panic!("another account took the profile");
            };
            does.ponders.store(false, Ordering::SeqCst);
            // The list of devices is the other account's: in the profile's own one, the
            // device of that name is the one whose keys are here.
            let then = then(keeps, BOB);
            let why = "You logged in as @bob:localhost, but this session is \
                 @alice:localhost's. Log in as that account (if your browser picks the \
                 other, sign out there first), or choose \"Log out\" to use another one.";
            assert_eq!(said, format!("{why}{then}"));
            asks_nothing_more(kind, &server).await;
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

/// The account as another server program may spell it: it is not taken for the same one,
/// but the device of that name may well be the one whose keys are here.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_again_under_another_spelling_never_logs_its_own_device_out() {
    for kind in KINDS {
        let (server, does) = server().await;
        let (paths, waits) = profile("other-spelling", kind, &server, &does).await;
        *does.user.lock().unwrap() = Some("@Alice:localhost");
        let Err(said) = ends(&paths, Some(waits), again(kind)).await else {
            panic!("another account took the profile");
        };
        assert!(said.starts_with("You logged in as @Alice:"), "{said}");
        assert!(!said.contains("not kept"), "{said}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        not_logged_out(&server);
        remove(&paths);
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

/// The store here is of the device before: the tokens of another one do not go into it.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_login_again_that_got_another_device_leaves_the_session_as_it_was() {
    let kind = ReauthKind::Browser;
    for keeps in [false, true] {
        let (server, does) = server().await;
        let (paths, waits) =
            at_an_earlier_start(async || profile("other-device", kind, &server, &does).await);
        let before = files(&paths.data_dir);
        *does.device.lock().unwrap() = Some("NEWER");
        does.keeps.store(keeps, Ordering::SeqCst);
        let Err(said) = ends(&paths, Some(waits.clone()), again(kind)).await else {
            panic!("another device took the store");
        };
        let why = "Server issued a new device ID: the local store here is not for that \
             device, so it was left as it is.";
        assert_eq!(said, format!("{why}{}", then(keeps, fake::ME)));
        logged_out_once(kind, &server);
        assert!(files(&paths.data_dir) == before, "the profile changed");

        // Its own device gets in then, with the store it has.
        *does.device.lock().unwrap() = None;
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

/// It may be the device whose keys are here, so it is not logged out either.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_login_again_whose_device_the_server_does_not_name_is_not_used() {
    let kind = ReauthKind::Browser;
    let (server, does) = server().await;
    let (paths, waits) =
        at_an_earlier_start(async || profile("no-device", kind, &server, &does).await);
    let before = files(&paths.data_dir);
    does.unnamed.store(true, Ordering::SeqCst);
    let Err(said) = ends(&paths, Some(waits), again(kind)).await else {
        panic!("a device without a name took the store");
    };
    assert_eq!(
        said,
        "the homeserver did not confirm the new login; try again here"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    not_logged_out(&server);
    assert!(files(&paths.data_dir) == before, "the profile changed");
    remove(&paths);
}

/// The keys here would be of the device asked for, and the tokens of another.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_browser_login_that_got_another_device_is_logged_out_and_nothing_is_kept() {
    let kind = ReauthKind::Browser;
    for keeps in [false, true] {
        let (server, does) = server().await;
        let paths = temp_paths("first-other-device");
        *does.device.lock().unwrap() = Some("ANOTHER");
        does.keeps.store(keeps, Ordering::SeqCst);
        let Err(said) = ends(&paths, None, login(kind, &server)).await else {
            panic!("another device was kept");
        };
        let why = "the homeserver logged you in as another device than the one asked for, and \
             encrypted messages would not work with that.";
        assert_eq!(said, format!("{why}{}", then(keeps, fake::ME)));
        logged_out_once(kind, &server);
        assert!(!paths.session_file().exists());
        assert!(!paths.store_dir().exists());
        remove(&paths);
    }
}

/// The session there was is not set aside for a login that is not kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_browser_login_that_got_another_device_leaves_the_session_before_as_it_was() {
    let kind = ReauthKind::Browser;
    let (server, does) = server().await;
    let (paths, _) =
        at_an_earlier_start(async || profile("before-other-device", kind, &server, &does).await);
    let before = files(&paths.data_dir);
    *does.device.lock().unwrap() = Some("ANOTHER");
    let Err(said) = ends(&paths, None, login(kind, &server)).await else {
        panic!("another device was kept");
    };
    assert!(said.contains("as another device"), "{said}");
    logged_out_once(kind, &server);
    assert!(files(&paths.data_dir) == before, "the profile changed");
    remove(&paths);
}

/// Only the server's word that it is another device counts against a first login: not that
/// it names none, refuses to say or does not answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_browser_login_is_kept_unless_the_server_names_another_device() {
    fn refused() -> Reply {
        Reply::Status(
            403,
            json!({ "errcode": "M_FORBIDDEN", "error": "x" }).to_string(),
        )
    }
    let kind = ReauthKind::Browser;
    let ways: [fn() -> Reply; 2] = [refused, || Reply::Never];
    let refuses = ways.map(|way| (false, Some(way)));
    for (unnamed, then) in [(false, None), (true, None)].into_iter().chain(refuses) {
        let (server, does) = server().await;
        let paths = temp_paths("first-device");
        does.unnamed.store(unnamed, Ordering::SeqCst);
        *does.then.lock().unwrap() = then;
        let (active, notice) = ends(&paths, None, login(kind, &server)).await.unwrap();
        assert_eq!(notice, None);
        assert_eq!(asked(&server, WHOAMI).len(), 2);
        let wanted = does.asked.lock().unwrap().clone();
        assert_eq!(Some(&active.target.device_id), wanted.as_ref());
        assert!(paths.session_file().exists());
        end(&paths, active).await;
        not_logged_out(&server);
        remove(&paths);
    }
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

    // Nor is it known whose list of devices it may be left in.
    does.keeps.store(true, Ordering::SeqCst);
    let Err(said) = ends(&paths, None, login(kind, &server)).await else {
        panic!("nobody said who logged in");
    };
    assert!(
        said.ends_with(&left("the account you logged in as")),
        "{said}"
    );
    remove(&paths);
}

/// "Login was refused" sent people looking for a typing mistake in the password, and what the
/// library said of the request told them nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_without_a_network_says_that_the_server_could_not_be_reached() {
    for kind in KINDS {
        let (server, does) = server().await;
        let (paths, waits) = profile("no-network", kind, &server, &does).await;
        let url = server.url.clone();
        // It goes while the login is under way, and is not there at all.
        does.cuts.store(true, Ordering::SeqCst);
        let during = "could not log in: the server could not be reached".to_owned();
        let before = format!("could not log in at {url:?}: the server could not be reached");
        let mut server = Some(server);
        for expected in [during, before] {
            for (waits, command) in [
                (Some(waits.clone()), again(kind)),
                (None, login_at(kind, url.clone())),
            ] {
                let Err(said) = ends(&paths, waits, command).await else {
                    panic!("nobody was there to log in at");
                };
                // (A saved session has the address with a slash at its end.)
                assert_eq!(said.replace("/\"", "\""), expected, "{kind:?}");
            }
            drop(server.take());
        }
        remove(&paths);
    }
}

/// A server that was starting again, or had too much to do, was said to have refused the login, or to
/// know none by the browser: people looked for a mistake of their own, or for another way in.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_refused_or_not_offered_only_where_the_server_says_so() {
    const WHERE: &str = "/auth_metadata";
    const BUSY: &str = "could not log in: the server has a problem; try again later";
    const SLOWER: &str = "could not log in: the server asks to slow down; try again in a moment";
    const LATE: &str = "could not log in: it took too long";
    const NOT_OFFERED: &str = "this homeserver does not offer browser login; use a password";
    let mut wrong = Vec::new();
    for (kind, path, status, code, expected) in [
        (ReauthKind::Password, LOGIN, 503, "M_UNKNOWN", BUSY),
        (ReauthKind::Password, LOGIN, 429, "M_LIMIT_EXCEEDED", SLOWER),
        (ReauthKind::Password, LOGIN, 408, "M_UNKNOWN", LATE),
        (
            ReauthKind::Password,
            LOGIN,
            403,
            "M_FORBIDDEN",
            "login was refused: not allowed",
        ),
        (
            ReauthKind::Password,
            LOGIN,
            400,
            "M_UNKNOWN",
            "login was refused: the server refused",
        ),
        (ReauthKind::Browser, WHERE, 503, "M_UNKNOWN", BUSY),
        (ReauthKind::Browser, WHERE, 429, "M_LIMIT_EXCEEDED", SLOWER),
        (ReauthKind::Browser, WHERE, 408, "M_UNKNOWN", LATE),
        (
            ReauthKind::Browser,
            WHERE,
            404,
            "M_UNRECOGNIZED",
            NOT_OFFERED,
        ),
        // One that does not know the address says so in its own way.
        (ReauthKind::Browser, WHERE, 404, "M_NOT_FOUND", NOT_OFFERED),
    ] {
        let (server, does) = server().await;
        *does.fails.lock().unwrap() = Some((path, status, code));
        let paths = temp_paths("says-no");
        let Err(said) = ends(&paths, None, login(kind, &server)).await else {
            panic!("the server answered {status}");
        };
        if said != expected {
            wrong.push(format!("{kind:?}, {status} {code}: {said}"));
        }
        remove(&paths);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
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
                Some(NotKept {
                    left: Left::Nothing,
                    account: None,
                })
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

/// The app closes after a login was sent, and before anything of it is saved: it waits a
/// moment for the logout of the session the server made, and for no server longer.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_closes_waits_a_moment_for_the_logout_of_a_login_not_begun_to_be_saved() {
    for answers in [true, false] {
        let saving = Saving::default();
        let sent = Arc::new(Notify::new());
        let gone = Arc::new(AtomicBool::new(false));
        let undo = {
            let gone = gone.clone();
            async move {
                let takes = if answers {
                    Duration::from_millis(200)
                } else {
                    LONG
                };
                tokio::time::sleep(takes).await;
                gone.store(true, Ordering::SeqCst);
                None
            }
        };
        let login = async {
            saving.see(async { Ok(()) }, undo).await?;
            sent.notify_one();
            std::future::pending::<Result<()>>().await
        };
        let mut closed = None;
        let through = beside(login, &saving, LONG, async |commands, _| {
            sent.notified().await;
            commands.send(MatrixCmd::Shutdown).unwrap();
            closed = Some(std::time::Instant::now());
        })
        .await;
        let waited = closed.unwrap().elapsed();
        assert!(matches!(through, Through::Closing(None)));
        assert_eq!(gone.load(Ordering::SeqCst), answers);
        assert!(waited < Duration::from_secs(5), "{waited:?}");
    }

    // Where nothing was sent there is nothing to wait for.
    let saving = Saving::default();
    let login = std::future::pending::<Result<()>>();
    let started = std::time::Instant::now();
    let through = beside(login, &saving, LONG, async |commands, _| {
        commands.send(MatrixCmd::Shutdown).unwrap();
    })
    .await;
    assert!(matches!(through, Through::Closing(None)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// The same with a server, for both kinds of login: its answer is still on its way.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_sent_when_the_app_closes_is_logged_out_before_the_worker_ends() {
    for kind in KINDS {
        let (server, does) = server().await;
        does.slow.store(true, Ordering::SeqCst);
        let paths = temp_paths("quit-sent");
        let (mut worker, commands, mut events) = worker(&paths);
        let sent = match kind {
            ReauthKind::Password => LOGIN,
            ReauthKind::Browser => TOKEN,
        };
        let command = login(kind, &server);
        let quitting = async {
            if kind == ReauthKind::Browser {
                let Some(MatrixEvent::BrowserLoginUrl(page)) = events.recv().await else {
                    panic!("no page is opened");
                };
                approve_page(&page).await;
            }
            while asked(&server, sent).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            commands.send(MatrixCmd::Shutdown).unwrap();
        };
        let ended = async {
            tokio::join!(
                worker.wait_for_login(None, None, None, Some(command)),
                quitting
            )
        };
        let (next, ()) = tokio::time::timeout(LONG, ended).await.expect("it went on");
        assert!(next.is_none(), "the worker went on");
        logged_out_once(kind, &server);
        assert!(!paths.session_file().exists());
        remove(&paths);
    }
}

/// `form`, drawn in every size it has to fit, in a terminal and in the browser.
fn drawn(form: &crate::modal::LoginForm) -> Vec<String> {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::platform::Platform;

    let draw = |(width, height, platform)| {
        let mut app = crate::app::App::demo();
        app.platform = platform;
        app.modal = Some(crate::modal::Modal::Login(form.clone()));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let cells = terminal.backend().buffer().content().iter();
        cells.map(|cell| cell.symbol()).collect()
    };
    [Platform::Terminal, Platform::Browser]
        .into_iter()
        .flat_map(|platform| [(36, 23, platform), (80, 24, platform)])
        .map(draw)
        .collect()
}

/// With names as long as they may be, on a phone and in the smallest terminal: all of it
/// is there to read, and "Log out" with it, where there is a session to log out.
#[test]
fn what_is_said_of_another_account_fits_a_phone_and_a_small_terminal() {
    use crate::modal::LoginForm;

    // Without the breaks and the frame between them.
    let letters = |text: &str| -> String { text.chars().filter(|c| c.is_alphanumeric()).collect() };
    let whole = |screen: &str, first: &str| {
        for part in [first, "sign it out there"] {
            assert!(letters(screen).contains(&letters(part)), "{screen}");
        }
    };
    let long = |letter: &str| format!("@{}:example.org", letter.repeat(240));
    for (expected, actual) in [
        (
            "@alice:example.org".to_owned(),
            "@bob:example.org".to_owned(),
        ),
        (long("a"), long("b")),
    ] {
        let left = left(&shown_account(&actual));
        let why = other_account(&expected, &actual);
        for kind in KINDS {
            let target = ReauthTarget {
                homeserver: "https://matrix.example.org".into(),
                user_id: expected.clone(),
                device_id: "OLD".into(),
                kind,
                client_id: None,
            };
            for screen in drawn(&LoginForm::reauth(target, format!("{why}{left}"))) {
                whole(&screen, "You logged in as");
                assert!(screen.contains(" Log out "), "{screen}");
            }
        }

        // The browser app's, where another tab has logged the session out meanwhile.
        let why = other_account_without_session(&expected, &actual);
        assert!(!why.contains("Log out"), "{why}");
        for screen in drawn(&LoginForm::new(Some(format!("{why}{left}")))) {
            whole(&screen, "Log in again as the one you want.");
        }
    }
}
