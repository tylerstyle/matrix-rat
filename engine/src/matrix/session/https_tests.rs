//! Where a login and a saved session send what they send: over https alone, unless the
//! user typed `http://`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::reqwest;
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use url::Url;

use super::by_browser::{BAD_LOGIN_PAGE, login_browser_tracked, reauth_browser_tracked};
use super::by_password::{login_password, reauth_password};
use super::homeserver::{LoginAt, PlainHttp, discover_within};
use super::restore::restore_with;
use super::tests::{TestKeyring, end, temp_paths};
use super::tls_front::Front;
use crate::logsafe::{self, PLAIN_HTTP};
use crate::matrix::auth::{ActiveSession, RestoreOutcome};
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::saving::Saving;
use crate::matrix::spaces::fake::{self, Reply, Request};
use crate::matrix::{MatrixEvent, WorkerOptions};
use crate::paths::Paths;

const WELL_KNOWN: &str = "/.well-known/matrix/client";
pub(super) const LOGIN: &str = "/_matrix/client/v3/login";
const REFRESH: &str = "/_matrix/client/v3/refresh";
const VERSIONS: &str = "/_matrix/client/versions";
pub(super) const WHOAMI: &str = "/_matrix/client/v3/account/whoami";
pub(super) const TOKEN: &str = "/oauth/token";
const PASSWORD: &str = "alicepass";

fn options() -> WorkerOptions {
    WorkerOptions::agent(SecretStoreMode::File)
}

/// A server that lets `fake::ME` in, as the device asked for or as `NEW`; `answer` has the
/// first say.
async fn server(
    answer: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> fake::Server {
    let answer = move |request: &Request| {
        answer(request).or_else(|| match request.path.as_str() {
            WELL_KNOWN => Some(not_found()),
            LOGIN => Some(Reply::Json(let_in(request).to_string())),
            _ => None,
        })
    };
    fake::Server::answering(json!({}), Box::new(answer)).await
}

fn let_in(request: &Request) -> serde_json::Value {
    let asked: serde_json::Value = serde_json::from_str(&request.body).unwrap();
    json!({
        "user_id": fake::ME,
        "access_token": "token",
        "refresh_token": "refresh-secret",
        "device_id": asked["device_id"].as_str().unwrap_or("NEW"),
    })
}

fn not_found() -> Reply {
    let body = json!({ "errcode": "M_NOT_FOUND", "error": "none" });
    Reply::Status(404, body.to_string())
}

fn names(homeserver: &str) -> Reply {
    Reply::Json(json!({ "m.homeserver": { "base_url": homeserver } }).to_string())
}

/// An https address whose settings name `homeserver`, and which has `itself` to say to
/// whether it is one as well.
async fn https_naming(
    homeserver: &str,
    itself: impl Fn() -> Option<Reply> + Send + Sync + 'static,
) -> (fake::Server, Front) {
    let homeserver = homeserver.to_owned();
    let server = server(move |request| match request.path.as_str() {
        WELL_KNOWN => Some(names(&homeserver)),
        VERSIONS => itself(),
        _ => None,
    })
    .await;
    let front = Front::of(&server).await;
    (server, front)
}

/// What `server` was asked at `path`, one body each.
pub(super) fn asked(server: &fake::Server, path: &str) -> Vec<String> {
    let requests = server.requests().into_iter();
    requests
        .filter(|request| request.path == path)
        .map(|request| request.body)
        .collect()
}

fn remove(paths: &Paths) {
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The text the login screen shows of a login that must not come to be.
fn refused<T>(login: Result<T>) -> String {
    let Err(err) = login else {
        panic!("it logged in");
    };
    let shown = format!("{err:#}");
    assert!(
        shown.starts_with("This server points to an unencrypted address (http://"),
        "{shown}"
    );
    assert!(shown.contains("), so nothing was sent to it. "), "{shown}");
    assert!(!shown.contains("_matrix"), "raw words: {shown}");
    assert_eq!(logsafe::kind_any(&err), PLAIN_HTTP);
    let logged = format!(
        "{} {:?}",
        logsafe::kind_any(&err),
        err.downcast_ref::<PlainHttp>()
    );
    assert!(!logged.contains("127.0.0.1"), "{logged}");
    shown
}

pub(super) async fn by_browser(
    paths: &Paths,
    homeserver: &str,
    events: &UnboundedSender<MatrixEvent>,
) -> Result<ActiveSession> {
    login_browser_tracked(
        paths,
        homeserver,
        events,
        &options(),
        None,
        &Saving::default(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_at_an_https_address_works_and_its_session_opens_there_again() {
    let server = server(|_| None).await;
    let front = Front::of(&server).await;
    let paths = temp_paths("https-login");
    for typed in [front.url.as_str(), front.url.trim_start_matches("https://")] {
        let active = login_password(&paths, typed, "alice", PASSWORD, &options()).await;
        let active = active.unwrap();
        assert_eq!(active.target.homeserver, format!("{}/", front.url));
        end(&paths, active).await;
    }
    let restored = restore_with(&paths, &options(), &TestKeyring::default()).await;
    let RestoreOutcome::Restored(active) = restored else {
        panic!("the session does not open");
    };
    active.client.whoami().await.unwrap_err();
    assert_eq!(asked(&server, WHOAMI).len(), 1);
    end(&paths, active).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_goes_to_no_plain_http_address_the_servers_own_settings_name() {
    let plain = server(|_| None).await;
    let (_server, front) = https_naming(&plain.url, || Some(not_found())).await;
    let paths = temp_paths("https-named");
    let (events, mut told) = unbounded_channel();
    for typed in [front.url.as_str(), front.url.trim_start_matches("https://")] {
        let login = login_password(&paths, typed, "alice", PASSWORD, &options()).await;
        let shown = refused(login);
        assert!(shown.contains(&format!("({})", plain.url)), "{shown}");
        assert!(shown.ends_with("type that address as the homeserver."));
        refused(by_browser(&paths, typed, &events).await);
    }
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    assert!(told.try_recv().is_err());
    assert!(!paths.session_file().exists() && !paths.store_dir().exists());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_made_at_the_address_typed_if_only_its_settings_lead_to_plain_http() {
    let plain = server(|_| None).await;
    let (named, moved) = (plain.url.clone(), format!("{}{WELL_KNOWN}", plain.url));
    let paths = temp_paths("https-itself");
    let settings: [Box<dyn Fn() -> Reply + Send + Sync>; 2] = [
        Box::new(move || names(&named)),
        Box::new(move || Reply::Moved(moved.clone())),
    ];
    for settings in settings {
        let server = server(move |request| (request.path == WELL_KNOWN).then(&settings)).await;
        let front = Front::of(&server).await;
        for typed in [front.url.as_str(), front.url.trim_start_matches("https://")] {
            let active = login_password(&paths, typed, "alice", PASSWORD, &options()).await;
            let active = active.unwrap();
            assert_eq!(active.target.homeserver, format!("{}/", front.url));
            end(&paths, active).await;
        }
        assert_eq!(asked(&server, LOGIN).len(), 2);
    }
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_does_not_say_whether_it_is_a_homeserver_is_not_waited_for_long() {
    let plain = server(|_| None).await;
    let (server, front) = https_naming(&plain.url, || Some(Reply::Never)).await;
    let asking = discover_within(LoginAt::Typed(&front.url), Duration::from_millis(500));
    let asking = tokio::time::timeout(Duration::from_secs(20), asking).await;
    refused(asking.expect("it waits on"));
    assert_eq!(asked(&server, VERSIONS).len(), 1);
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_hides_its_server_or_is_of_another_kind_is_not_shown_as_one_to_type() {
    for named in [
        "http://matrix.example@127.0.0.1:1",
        "http://matrix.example:x@127.0.0.1:1",
        "ftp://127.0.0.1:1",
    ] {
        let (_server, front) = https_naming(named, || Some(not_found())).await;
        let login = discover_within(LoginAt::Typed(&front.url), Duration::from_secs(5)).await;
        let shown = refused(login);
        assert!(shown.contains("address (http://), so"), "{named}: {shown}");
        assert!(shown.contains("your server's address"), "{named}: {shown}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_servers_settings_are_not_fetched_over_plain_http() {
    // Nor is the server asked that is named there.
    let any = server(|_| None).await;
    let named = any.url.clone();
    let plain = server(move |request| (request.path == WELL_KNOWN).then(|| names(&named))).await;
    let elsewhere = format!("{}{WELL_KNOWN}", plain.url);
    let server = server(move |request| match request.path.as_str() {
        WELL_KNOWN => Some(Reply::Moved(elsewhere.clone())),
        _ => Some(not_found()),
    })
    .await;
    let front = Front::of(&server).await;
    let paths = temp_paths("https-settings");
    let login = login_password(&paths, &front.url, "alice", PASSWORD, &options()).await;
    let shown = refused(login);
    assert!(shown.contains("(http://)"), "{shown}");
    assert!(shown.ends_with("type your server's address with http:// in front."));
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    assert!(any.requests().is_empty(), "{:?}", any.requests());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_is_not_sent_on_to_plain_http() {
    let plain = server(|_| None).await;
    let elsewhere = format!("{}{LOGIN}", plain.url);
    let server =
        server(move |request| (request.path == LOGIN).then(|| Reply::Moved(elsewhere.clone())))
            .await;
    let front = Front::of(&server).await;
    let paths = temp_paths("https-moved");
    refused(login_password(&paths, &front.url, "alice", PASSWORD, &options()).await);
    assert!(!asked(&server, LOGIN).is_empty());
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    assert!(!paths.session_file().exists());
    remove(&paths);
}

/// The answer to a login can name an address of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_stays_at_the_server_that_let_it_in() {
    let other = server(|_| None).await;
    let elsewhere = other.url.clone();
    let server = server(move |request| {
        (request.path == LOGIN).then(|| {
            let mut session = let_in(request);
            session["well_known"] = json!({ "m.homeserver": { "base_url": elsewhere } });
            Reply::Json(session.to_string())
        })
    })
    .await;
    let paths = temp_paths("https-stays");
    let active = login_password(&paths, &server.url, "alice", PASSWORD, &options()).await;
    let active = active.unwrap();
    assert_eq!(active.target.homeserver, format!("{}/", server.url));
    // What the client does by itself once it is logged in.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(other.requests().is_empty(), "{:?}", other.requests());
    end(&paths, active).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_saved_on_https_sends_no_token_on_to_plain_http() {
    let plain = server(|_| None).await;
    let elsewhere = plain.url.clone();
    let server = server(move |request| {
        let kept = [WELL_KNOWN, LOGIN, VERSIONS];
        let moved = !kept.contains(&request.path.as_str());
        moved.then(|| Reply::Moved(format!("{elsewhere}{}", request.path)))
    })
    .await;
    let front = Front::of(&server).await;
    let paths = temp_paths("https-session");
    let active = login_password(&paths, &front.url, "alice", PASSWORD, &options()).await;
    end(&paths, active.unwrap()).await;

    let restored = restore_with(&paths, &options(), &TestKeyring::default()).await;
    let RestoreOutcome::Restored(active) = restored else {
        panic!("the session does not open");
    };
    let renewed = active.client.refresh_access_token().await.unwrap_err();
    let known = active.client.whoami().await.unwrap_err();
    let sent = asked(&server, REFRESH);
    assert!(sent[0].contains("refresh-secret"), "{sent:?}");
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    // What Settings > Connection and the log say of it.
    assert_eq!(logsafe::kind(&renewed), PLAIN_HTTP);
    assert_eq!(logsafe::kind(&known), PLAIN_HTTP);
    end(&paths, active).await;
    remove(&paths);
}

/// As in a network at home: the address is typed with `http://`, whatever it names then.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_typed_with_http_logs_in_and_its_session_opens_and_logs_in_again() {
    let home = server(|_| None).await;
    let named = home.url.clone();
    let door = server(move |request| (request.path == WELL_KNOWN).then(|| names(&named))).await;
    let paths = temp_paths("http-typed");
    for typed in [door.url.clone(), door.url.replace("http", "HTTP")] {
        let active = login_password(&paths, &typed, "alice", PASSWORD, &options()).await;
        end(&paths, active.unwrap()).await;
    }
    let typed = format!(" {} ", home.url);
    let active = login_password(&paths, &typed, "alice", PASSWORD, &options()).await;
    let first = active.unwrap();
    assert_eq!(first.target.homeserver, format!("{}/", home.url));
    end(&paths, first).await;

    let restored = restore_with(&paths, &options(), &TestKeyring::default()).await;
    let RestoreOutcome::Restored(active) = restored else {
        panic!("the session does not open");
    };
    let (target, passphrase) = (active.target.clone(), active.passphrase.clone());
    end(&paths, active).await;
    let before = asked(&home, LOGIN).len();
    let again = reauth_password(
        &paths,
        &target,
        PASSWORD,
        &passphrase,
        false,
        None,
        &options(),
    )
    .await;
    let again = again.unwrap();
    assert!(again.kept_device);
    let sent = asked(&home, LOGIN);
    assert_eq!(sent.len(), before + 1);
    assert!(sent[before].contains(PASSWORD));
    end(&paths, again.session).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_again_on_https_stays_there_if_the_settings_name_a_plain_http_address() {
    let plain = server(|_| None).await;
    let (server, front) = https_naming(&plain.url, || None).await;
    let paths = temp_paths("https-again-itself");
    let active = login_password(&paths, &front.url, "alice", PASSWORD, &options()).await;
    let active = active.unwrap();
    let (target, passphrase) = (active.target.clone(), active.passphrase.clone());
    end(&paths, active).await;

    let again = reauth_password(
        &paths,
        &target,
        PASSWORD,
        &passphrase,
        false,
        None,
        &options(),
    )
    .await;
    let again = again.unwrap();
    assert!(again.kept_device);
    assert_eq!(again.session.target.homeserver, format!("{}/", front.url));
    assert_eq!(again.session.passphrase, passphrase);
    end(&paths, again.session).await;
    assert_eq!(asked(&server, LOGIN).len(), 2);
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());

    assert!(!paths.data_dir.join("store.previous.1").exists());
    let restored = restore_with(&paths, &options(), &TestKeyring::default()).await;
    let RestoreOutcome::Restored(active) = restored else {
        panic!("the session does not open");
    };
    end(&paths, active).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_again_on_https_goes_to_no_plain_http_address_and_the_session_is_kept() {
    let plain = server(|_| None).await;
    let (named, moved) = (plain.url.clone(), Arc::new(AtomicBool::new(false)));
    let now = moved.clone();
    let server = server(move |request| {
        if !now.load(Ordering::SeqCst) {
            return None;
        }
        match request.path.as_str() {
            WELL_KNOWN => Some(names(&named)),
            VERSIONS => Some(not_found()),
            _ => None,
        }
    })
    .await;
    let front = Front::of(&server).await;
    let paths = temp_paths("https-again");
    let active = login_password(&paths, &front.url, "alice", PASSWORD, &options()).await;
    let active = active.unwrap();
    let (target, passphrase) = (active.target.clone(), active.passphrase.clone());
    end(&paths, active).await;
    let saved = std::fs::read(paths.session_file()).unwrap();

    moved.store(true, Ordering::SeqCst);
    let again = reauth_password(
        &paths,
        &target,
        PASSWORD,
        &passphrase,
        false,
        None,
        &options(),
    )
    .await;
    let shown = refused(again);
    assert!(shown.ends_with("Your session and its keys are kept: try again later."));
    let (events, _told) = unbounded_channel();
    let (options, saving) = (options(), Saving::default());
    let again = reauth_browser_tracked(
        &paths,
        &target,
        &events,
        &passphrase,
        false,
        None,
        &options,
        None,
        &saving,
    );
    refused(again.await);
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());

    assert_eq!(std::fs::read(paths.session_file()).unwrap(), saved);
    assert!(!paths.data_dir.join("store.previous.1").exists());
    let restored = restore_with(&paths, &options, &TestKeyring::default()).await;
    let RestoreOutcome::Restored(active) = restored else {
        panic!("the session does not open");
    };
    end(&paths, active).await;
    remove(&paths);
}

/// A homeserver with a login by the browser, once its address is set; the page is at
/// `page` (`None`: at the server itself), and `answer` has the first say.
pub(super) async fn with_browser_login(
    page: Option<&str>,
    answer: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> (fake::Server, Arc<OnceLock<String>>) {
    let base: Arc<OnceLock<String>> = Arc::default();
    let (at, page) = (base.clone(), page.map(str::to_owned));
    let server = server(move |request| {
        let base = at.get()?;
        if let Some(reply) = answer(request) {
            return Some(reply);
        }
        if request.path == "/oauth/register" {
            return Some(Reply::Json(json!({ "client_id": "rat" }).to_string()));
        }
        let page = page.clone().unwrap_or(format!("{base}/oauth/authorize"));
        request.path.ends_with("/auth_metadata").then(|| {
            let metadata = json!({
                "issuer": base,
                "authorization_endpoint": page,
                "token_endpoint": format!("{base}{TOKEN}"),
                "registration_endpoint": format!("{base}/oauth/register"),
                "revocation_endpoint": format!("{base}/oauth/revoke"),
                "response_types_supported": ["code"],
                "response_modes_supported": ["query", "fragment"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
            });
            Reply::Json(metadata.to_string())
        })
    })
    .await;
    (server, base)
}

/// The same on plain http.
async fn with_login_page(page: Option<&str>) -> fake::Server {
    let (server, base) = with_browser_login(page, |_| None).await;
    let _ = base.set(server.url.clone());
    server
}

/// What the browser does with the page of a login: it comes back with a code, which has the
/// device in it that was asked for.
async fn approve(mut told: UnboundedReceiver<MatrixEvent>) {
    let Some(MatrixEvent::BrowserLoginUrl(page)) = told.recv().await else {
        panic!("no page is opened");
    };
    approve_page(&page).await;
    // The login has more to say than the page.
    while told.recv().await.is_some() {}
}

pub(super) async fn approve_page(page: &str) {
    let page = Url::parse(page).unwrap();
    let asked: HashMap<_, _> = page.query_pairs().into_owned().collect();
    let mut back = Url::parse(&asked["redirect_uri"]).unwrap();
    let mut scopes = asked["scope"].split(' ');
    let device = scopes.find_map(|scope| scope.strip_prefix("urn:matrix:client:device:"));
    back.query_pairs_mut()
        .append_pair("code", &format!("approved-{}", device.unwrap()))
        .append_pair("state", &asked["state"]);
    reqwest::get(back).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_login_whose_code_would_go_over_plain_http_says_so() {
    let plain = server(|_| None).await;
    let elsewhere = format!("{}{TOKEN}", plain.url);
    let (server, base) = with_browser_login(None, move |request| {
        (request.path == TOKEN).then(|| Reply::Moved(elsewhere.clone()))
    })
    .await;
    let front = Front::of(&server).await;
    base.set(front.url.clone()).unwrap();
    let paths = temp_paths("https-code");
    let (events, told) = unbounded_channel();
    let browser = tokio::spawn(approve(told));
    let login = by_browser(&paths, &front.url, &events);
    let login = tokio::time::timeout(Duration::from_secs(20), login).await;
    refused(login.expect("it waits on"));
    browser.abort();
    assert!(asked(&server, TOKEN)[0].contains("code=approved"));
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    assert!(!paths.session_file().exists());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_sessions_token_is_not_renewed_over_plain_http_and_the_log_says_so() {
    let plain = server(|_| None).await;
    let elsewhere = format!("{}{TOKEN}", plain.url);
    let expired = Arc::new(AtomicBool::new(false));
    let now = expired.clone();
    let (server, base) = with_browser_login(None, move |request| match request.path.as_str() {
        TOKEN if request.body.contains("grant_type=refresh_token") => {
            Some(Reply::Moved(elsewhere.clone()))
        }
        TOKEN => {
            let tokens = json!({
                "access_token": "token",
                "refresh_token": "refresh-secret",
                "token_type": "Bearer",
                "expires_in": 300,
            });
            Some(Reply::Json(tokens.to_string()))
        }
        WHOAMI if now.load(Ordering::SeqCst) => {
            let expired =
                json!({ "errcode": "M_UNKNOWN_TOKEN", "error": "x", "soft_logout": true });
            Some(Reply::Status(401, expired.to_string()))
        }
        WHOAMI => Some(Reply::Json(json!({ "user_id": fake::ME }).to_string())),
        _ => None,
    })
    .await;
    let front = Front::of(&server).await;
    base.set(front.url.clone()).unwrap();
    let paths = temp_paths("https-renewed");
    let (events, told) = unbounded_channel();
    let browser = tokio::spawn(approve(told));
    let login = by_browser(&paths, &front.url, &events);
    let login = tokio::time::timeout(Duration::from_secs(20), login).await;
    let active = login.expect("it waits on").unwrap();
    browser.abort();

    let renewed = active.client.refresh_access_token().await.unwrap_err();
    expired.store(true, Ordering::SeqCst);
    let known = active.client.whoami().await.unwrap_err();
    let sent = asked(&server, TOKEN);
    assert!(sent[1].contains("refresh-secret"), "{sent:?}");
    assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    assert_eq!(logsafe::kind(&renewed), PLAIN_HTTP);
    // As the sync has it.
    let known = matrix_sdk::Error::from(known);
    assert_eq!(logsafe::kind(&known), PLAIN_HTTP);
    end(&paths, active).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_page_that_is_no_safe_web_address_is_not_opened() {
    let paths = temp_paths("page-refused");
    for page in [
        "file:///tmp/x",
        "smb://files.example.net/x",
        "ssh://example.net/x",
        "http://matrix.example.org@example.net/authorize",
        &format!("https://example.net/{}", "a".repeat(4096)),
    ] {
        let server = with_login_page(Some(page)).await;
        let (events, mut told) = unbounded_channel();
        let login = by_browser(&paths, &server.url, &events);
        let login = tokio::time::timeout(Duration::from_secs(20), login).await;
        let Err(err) = login.unwrap_or_else(|_| panic!("it waits for {page}")) else {
            panic!("it logged in with {page}");
        };
        assert_eq!(format!("{err:#}"), BAD_LOGIN_PAGE);
        assert!(told.try_recv().is_err(), "{page} is opened");
    }
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_login_page_of_a_homeserver_on_plain_http_may_be_on_plain_http_as_well() {
    let paths = temp_paths("page-opened");
    for page in [
        None,
        Some("http://login.example.org/authorize"),
        Some("https://account.example.org/authorize"),
    ] {
        let server = with_login_page(page).await;
        let (events, mut told) = unbounded_channel();
        let opened = tokio::select! {
            _ = by_browser(&paths, &server.url, &events) => panic!("it ended by itself"),
            opened = tokio::time::timeout(Duration::from_secs(20), told.recv()) => opened,
        };
        let Ok(Some(MatrixEvent::BrowserLoginUrl(opened))) = opened else {
            panic!("no page is opened: {page:?}");
        };
        let page = page.map_or(format!("{}/oauth/authorize", server.url), str::to_owned);
        assert!(opened.starts_with(&format!("{page}?")), "{opened}");
    }
    remove(&paths);
}
