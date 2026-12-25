//! The login by a code, against a server and a second device the tests play.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use matrix_sdk::authentication::oauth::qrcode::{
    GrantLoginProgress, QRCodeGrantLoginError, QrAuthMessage, QrCodeData, QrProgress,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::super::tests::{
    DISK, TestKeyring, at_an_earlier_start, end, identity_in, logged_in, temp_paths,
};
use super::super::tls_front::Front;
use super::*;
use crate::matrix::grant::tests::{State, client as phone, client_at as phone_at, server};
use crate::matrix::keyring::KeyringError;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, spawn_with};

const LONG: Duration = Duration::from_secs(60);

/// What the server is asked to end a login with.
const REVOKED: &str = "/oauth/revoke";

/// The device that is logged in already: it scans `code`, shows its digits, and lets the
/// login go on where it is asked to.
fn scan(
    phone: &Client,
    code: &[u8],
) -> (
    oneshot::Receiver<u8>,
    JoinHandle<std::result::Result<(), QRCodeGrantLoginError>>,
) {
    let (show, shown) = oneshot::channel();
    let data = QrCodeData::from_bytes(code).expect("the code holds a login");
    let phone = phone.clone();
    let task = tokio::spawn(async move {
        let oauth = phone.oauth();
        let grant = oauth.grant_login_with_qr_code().scan(&data);
        let mut progress = Box::pin(grant.subscribe_to_progress());
        let watching = tokio::spawn(async move {
            let mut show = Some(show);
            while let Some(news) = progress.next().await {
                match news {
                    GrantLoginProgress::EstablishingSecureChannel(QrProgress { check_code }) => {
                        if let Some(show) = show.take() {
                            let _ = show.send(check_code);
                        }
                    }
                    GrantLoginProgress::WaitingForAuth {
                        continuation_sender,
                        ..
                    } => {
                        let _ = continuation_sender.confirm().await;
                    }
                    GrantLoginProgress::Starting
                    | GrantLoginProgress::SyncingSecrets
                    | GrantLoginProgress::Done => {}
                }
            }
        });
        let ended = grant.await;
        watching.abort();
        ended
    });
    (shown, task)
}

/// A login by a code under way.
struct Run {
    steps: UnboundedReceiver<QrLoginStep>,
    typed: UnboundedSender<u8>,
    stop: watch::Sender<Stop>,
    task: JoinHandle<std::result::Result<ActiveSession, NotLoggedIn>>,
}

impl Run {
    fn start<K: KeyringBackend + 'static>(
        paths: &Paths,
        server: &fake::Server,
        mode: SecretStoreMode,
        keyring: &Arc<K>,
        times: Times,
    ) -> Self {
        let (typed, digits) = unbounded_channel();
        let (stop, stopping) = watch::channel(Stop::No);
        let (tell, steps) = unbounded_channel();
        let (paths, homeserver) = (paths.clone(), server.url.clone());
        let keyring = keyring.clone();
        let task = tokio::spawn(async move {
            let attempt = Attempt {
                paths: &paths,
                homeserver: &homeserver,
                options: &WorkerOptions::agent(mode),
                slot: None,
                digits,
                stop: stopping,
                times,
            };
            login_with(attempt, &*keyring, move |step| {
                let _ = tell.send(step);
            })
            .await
        });
        Self {
            steps,
            typed,
            stop,
            task,
        }
    }

    async fn step(&mut self) -> QrLoginStep {
        tokio::time::timeout(LONG, self.steps.recv())
            .await
            .expect("no step came")
            .expect("it ended")
    }

    /// The approval on the page, and what the server is silent about from then on. Not
    /// before the first question for the tokens: until then the other device looks
    /// whether the new one is there already, and goes no further if it is.
    async fn approve(server: &fake::Server, state: &Mutex<State>, silent: &[&'static str]) {
        until_asked(server, "/oauth/token").await;
        let mut state = state.lock().unwrap();
        state.approved = Some(true);
        state.silent.extend(silent);
    }

    async fn code(&mut self) -> Vec<u8> {
        match self.step().await {
            QrLoginStep::Code(data) => data.0,
            other => panic!("not a code: {other:?}"),
        }
    }

    /// Up to the approval: `phone` scanned the code, and its digits were typed.
    async fn scanned(
        &mut self,
        phone: &Client,
    ) -> JoinHandle<std::result::Result<(), QRCodeGrantLoginError>> {
        let code = self.code().await;
        let (digits, phone) = scan(phone, &code);
        assert_eq!(self.step().await, QrLoginStep::Scanned);
        self.typed.send(digits.await.unwrap()).unwrap();
        assert_eq!(
            self.step().await,
            QrLoginStep::Approve {
                user_code: Some("ABCD-EFGH".to_owned())
            }
        );
        phone
    }

    async fn ended(self) -> std::result::Result<ActiveSession, NotLoggedIn> {
        tokio::time::timeout(LONG, self.task)
            .await
            .expect("it goes on")
            .unwrap()
    }

    async fn failed(self) -> NotLoggedIn {
        match self.ended().await {
            Ok(_) => panic!("it is logged in"),
            Err(failed) => failed,
        }
    }
}

fn asked(server: &fake::Server, path: &str) -> usize {
    let requests = server.requests();
    requests
        .iter()
        .filter(|asked| asked.path.ends_with(path))
        .count()
}

/// Waits until the server was asked for `path`.
async fn until_asked(server: &fake::Server, path: &str) {
    tokio::time::timeout(LONG, async {
        while asked(server, path) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{path} was not asked for"));
}

/// Everything below a folder, with what is in the files.
fn everything_in(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![dir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path.clone());
                found.insert(path, None);
            } else {
                let content = std::fs::read(&path).unwrap();
                found.insert(path, Some(content));
            }
        }
    }
    found
}

/// Asserts that everything below `dir` is as it was `before`. Of what is not, it says the
/// name and the size, never what is in it.
#[track_caller]
fn assert_as_it_was(dir: &Path, before: &BTreeMap<PathBuf, Option<Vec<u8>>>, when: &str) {
    let now = everything_in(dir);
    let what = |found: Option<&Option<Vec<u8>>>| match found {
        None => "nothing".to_owned(),
        Some(None) => "a folder".to_owned(),
        Some(Some(content)) => format!("{} bytes", content.len()),
    };
    let paths: BTreeSet<&PathBuf> = before.keys().chain(now.keys()).collect();
    let changed: Vec<String> = paths
        .into_iter()
        .filter(|path| before.get(*path) != now.get(*path))
        .map(|path| {
            let name = path.strip_prefix(dir).unwrap().display();
            let (was, is) = (what(before.get(path)), what(now.get(path)));
            format!("{name}: {was} before, {is} now")
        })
        .collect();
    assert!(
        changed.is_empty(),
        "the profile is not as it was ({when}): {changed:#?}"
    );
}

/// A profile with a session of before in it, closed; its device is `OLD`.
async fn profile_with_a_session(
    tag: &str,
    mode: SecretStoreMode,
    keyring: &TestKeyring,
) -> (Paths, String) {
    let paths = temp_paths(tag);
    let options = WorkerOptions::agent(mode);
    let key = at_an_earlier_start(async || {
        let old = commit_fresh_session(&paths, logged_in("OLD").await, &options, keyring)
            .await
            .unwrap();
        end(&paths, old).await;
        identity_in(&paths, keyring, "OLD").await
    });
    (paths, key)
}

fn remove(paths: &Paths) {
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

fn set_aside(paths: &Paths) -> Paths {
    Paths {
        data_dir: paths.data_dir.join("store.previous.1"),
        ..paths.clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scanned_code_logs_in_with_all_keys_and_the_store_it_worked_on_becomes_the_profiles() {
    let (server, state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let (paths, old_key) =
        profile_with_a_session("code-login", SecretStoreMode::File, &keyring).await;
    let before = everything_in(&paths.data_dir);
    let phone = phone(&server).await;
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    let granting = run.scanned(&phone).await;

    // The client works on the disk already, in a folder of its own for its owner alone,
    // and nothing of the session before has changed.
    use std::os::unix::fs::PermissionsExt;
    let folder = paths.login_store_dir();
    let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(folder.join(CRYPTO_DB).is_file());
    let mut now = everything_in(&paths.data_dir);
    now.retain(|path, _| !path.starts_with(&folder));
    assert!(
        now == before,
        "the profile changed before the login was complete"
    );

    Run::approve(&server, &state, &[]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    let active = run.ended().await.unwrap_or_else(|end| panic!("{end:?}"));
    granting.await.unwrap().expect("the phone let it in");
    let device = active.client.device_id().unwrap().to_string();
    let key = active.client.encryption().ed25519_key().await.unwrap();
    // The device is named by its key, which the store in its place holds.
    assert_eq!(
        active
            .client
            .encryption()
            .curve25519_key()
            .await
            .unwrap()
            .to_base64(),
        device
    );
    let keys = active
        .client
        .encryption()
        .cross_signing_status()
        .await
        .unwrap();
    assert!(keys.is_complete(), "keys are missing: {keys:?}");
    assert_eq!(active.target.kind, ReauthKind::Browser);
    assert_eq!(active.target.client_id.as_deref(), Some("phone"));
    assert!(!folder.exists());
    assert_eq!(asked(&server, REVOKED), 0);
    // It is named in the account's list of devices.
    let named = server
        .requests()
        .into_iter()
        .find(|asked| asked.method == "PUT" && asked.path.ends_with(&format!("/devices/{device}")));
    assert!(named.is_some_and(|asked| asked.body.contains("\"matrix-rat\"")));
    end(&paths, active).await;

    // The next start opens it: the same device with the same keys.
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let RestoreOutcome::Restored(again) = restore_with(&paths, &options, &*keyring).await else {
        panic!("the login does not open again");
    };
    assert_eq!(again.client.device_id().unwrap().as_str(), device);
    assert_eq!(again.client.encryption().ed25519_key().await.unwrap(), key);
    let keys = again
        .client
        .encryption()
        .cross_signing_status()
        .await
        .unwrap();
    assert!(keys.is_complete(), "keys were lost: {keys:?}");
    end(&paths, again).await;
    // The store of before is whole where every login puts it.
    assert_eq!(
        identity_in(&set_aside(&paths), &keyring, "OLD").await,
        old_key
    );
    remove(&paths);
}

/// Where a login is stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Asking,
    Code,
    Digits,
    Approval,
    /// The tokens came, which no step has told yet.
    Tokens,
    Keys,
}

#[tokio::test(flavor = "multi_thread")]
async fn stopped_at_any_step_it_leaves_no_device_and_no_folder_and_the_session_as_it_was() {
    let keyring = Arc::new(TestKeyring::default());
    for (at, stop) in [
        (At::Asking, Stop::Cancel),
        (At::Code, Stop::Cancel),
        (At::Digits, Stop::Cancel),
        (At::Approval, Stop::Cancel),
        (At::Tokens, Stop::Cancel),
        (At::Keys, Stop::Cancel),
        (At::Code, Stop::Quit),
        (At::Keys, Stop::Quit),
    ] {
        let (server, state) = server().await;
        let tag = format!("code-stopped-{at:?}-{stop:?}");
        let (paths, _) = profile_with_a_session(&tag, SecretStoreMode::File, &keyring).await;
        let before = everything_in(&paths.data_dir);
        let phone = phone(&server).await;
        if at == At::Asking {
            state.lock().unwrap().silent.push("/auth_metadata");
        }
        let mut run = Run::start(
            &paths,
            &server,
            SecretStoreMode::File,
            &keyring,
            Times::default(),
        );
        match at {
            At::Asking => until_asked(&server, "/auth_metadata").await,
            At::Code => drop(run.code().await),
            At::Digits => {
                let code = run.code().await;
                scan(&phone, &code);
                assert_eq!(run.step().await, QrLoginStep::Scanned);
            }
            At::Approval | At::Tokens | At::Keys => {
                run.scanned(&phone).await;
                if at == At::Tokens {
                    // Who it is now.
                    Run::approve(&server, &state, &["/account/whoami"]).await;
                    until_asked(&server, "/account/whoami").await;
                }
                if at == At::Keys {
                    // The phone looks for the new device before it sends the keys.
                    Run::approve(&server, &state, &["/devices/"]).await;
                    assert_eq!(run.step().await, QrLoginStep::Keys);
                }
            }
        }
        run.stop.send_replace(stop);
        let failed = run.failed().await;
        let has_tokens = matches!(at, At::Tokens | At::Keys);
        assert_eq!(
            failed,
            NotLoggedIn {
                end: QrLoginEnd::Cancelled,
                left: if at == At::Approval {
                    Left::IfApproved
                } else {
                    Left::Nothing
                },
            },
            "{at:?}"
        );
        assert_eq!(asked(&server, REVOKED), usize::from(has_tokens), "{at:?}");
        assert_as_it_was(&paths.data_dir, &before, &format!("{at:?}, {stop:?}"));
        remove(&paths);
    }
}

/// What cannot go at first is a folder closed to writing here, in place of the journal that
/// a late connection makes beside a database just deleted.
#[tokio::test]
async fn a_folder_that_cannot_go_while_a_file_in_it_is_open_goes_once_that_is_closed() {
    use std::os::unix::fs::PermissionsExt;
    // Before the folder is made: nobody would take it away.
    if !Path::new("/proc/self/fd").exists() {
        return eprintln!("skipped: without /proc what is open cannot be told");
    }
    let paths = temp_paths("code-delete-again");
    let dir = paths.login_store_dir();
    let inner = dir.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("file"), b"x").unwrap();
    let open = std::fs::File::open(inner.join("file")).unwrap();
    let mode = |mode| std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(mode));
    mode(0o500).unwrap();
    let closes = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Gone already where every folder can be written to, as for root.
        let _ = mode(0o700);
        drop(open);
    };
    let (gone, ()) = tokio::join!(delete(&dir), closes);
    assert!(gone && !dir.exists());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_could_not_be_logged_out_is_said_to_be_left() {
    let keyring = Arc::new(TestKeyring::default());
    let short = Times {
        log_out: Duration::from_millis(300),
        ..Times::default()
    };
    let closing = Times {
        log_out: LONG,
        log_out_closing: Duration::from_millis(300),
        ..Times::default()
    };
    for (silent, failing, stop, times) in [
        (None, Some(REVOKED), Stop::Cancel, short),
        (Some(REVOKED), None, Stop::Cancel, short),
        // The app waits a few seconds only when it is closed.
        (Some(REVOKED), None, Stop::Quit, closing),
    ] {
        let (server, state) = server().await;
        let paths = temp_paths("code-left");
        let phone = phone(&server).await;
        let mut run = Run::start(&paths, &server, SecretStoreMode::File, &keyring, times);
        run.scanned(&phone).await;
        Run::approve(&server, &state, &["/devices/"]).await;
        assert_eq!(run.step().await, QrLoginStep::Keys);
        state.lock().unwrap().silent.extend(silent);
        state.lock().unwrap().failing = failing;
        run.stop.send_replace(stop);
        let failed = tokio::time::timeout(Duration::from_secs(20), run.failed()).await;
        assert_eq!(failed.expect("it waits on").left, Left::Device);
        assert_ne!(asked(&server, REVOKED), 0, "nobody asked the server");
        assert!(!paths.login_store_dir().exists());
        remove(&paths);
    }
}

/// After minutes of asking whether the other device has written something, a server that
/// counts requests may be tired of this one just when it is to log it out.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_the_server_does_not_log_out_at_once_is_logged_out_a_moment_later() {
    let (server, state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-later");
    let phone = phone(&server).await;
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    run.scanned(&phone).await;
    Run::approve(&server, &state, &["/devices/"]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    state.lock().unwrap().failing = Some(REVOKED);
    run.stop.send_replace(Stop::Cancel);
    until_asked(&server, REVOKED).await;
    state.lock().unwrap().failing = None;
    assert_eq!(run.failed().await, QrLoginEnd::Cancelled.into());
    // As RFC 7009 has it, twice the same: with the token that does not run out while the
    // login waits for something here, and that one alone.
    let bodies: Vec<String> = server
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with(REVOKED))
        .map(|request| request.body)
        .collect();
    let asked = "token=phone-refresh&token_type_hint=refresh_token&client_id=phone";
    assert_eq!(bodies, [asked, asked]);
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_digits_ask_for_no_login() {
    let (server, _state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-digits");
    let phone = phone(&server).await;
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    let code = run.code().await;
    let (digits, _phone) = scan(&phone, &code);
    assert_eq!(run.step().await, QrLoginStep::Scanned);
    run.typed.send((digits.await.unwrap() + 1) % 100).unwrap();
    assert_eq!(run.failed().await, QrLoginEnd::WrongDigits.into());
    assert_eq!(asked(&server, "/oauth/device"), 0);
    assert_eq!(asked(&server, "/oauth/token"), 0);
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_refused_where_it_is_approved_leaves_nothing() {
    let (server, state) = server().await;
    state.lock().unwrap().approved = Some(false);
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-refused");
    let phone = phone(&server).await;
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    run.scanned(&phone).await;
    assert_eq!(run.failed().await, QrLoginEnd::NotApproved.into());
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

/// The answer of a server that logged in `device`.
fn who(device: Option<&str>) -> fake::Reply {
    let mut who = json!({ "user_id": fake::ME });
    if let Some(device) = device {
        who["device_id"] = device.into();
    }
    fake::Reply::Json(who.to_string())
}

/// The keys here would be of the device asked for, and the tokens of another.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_got_another_device_is_logged_out_whatever_the_other_device_shows() {
    let keyring = Arc::new(TestKeyring::default());
    let times = Times {
        named: LONG,
        ..Times::default()
    };
    for (silent, keys_first, failing, left) in [
        // The other device lets this one in and sends the account's keys.
        (None, false, None, Left::Nothing),
        // They are not waited for.
        (Some("/devices/"), false, None, Left::Nothing),
        // The server first refuses the keys made here, without saying why.
        (None, true, None, Left::Nothing),
        (None, false, Some(REVOKED), Left::Device),
    ] {
        let (server, state) = server().await;
        let (paths, _) =
            profile_with_a_session("code-other-device", SecretStoreMode::File, &keyring).await;
        let before = everything_in(&paths.data_dir);
        let phone = phone(&server).await;
        let mode = SecretStoreMode::File;
        let short = Times {
            log_out: Duration::from_millis(300),
            ..times
        };
        let times = if failing.is_some() { short } else { times };
        let mut run = Run::start(&paths, &server, mode, &keyring, times);
        run.scanned(&phone).await;
        {
            let mut state = state.lock().unwrap();
            state.then = Some(who(Some("ANOTHER")));
            state.keys_first = keys_first;
            state.failing = failing;
        }
        Run::approve(&server, &state, silent.as_slice()).await;
        assert_eq!(run.step().await, QrLoginStep::Keys);
        let end = QrLoginEnd::OtherDevice;
        assert_eq!(run.failed().await, NotLoggedIn { end, left });
        assert_ne!(asked(&server, REVOKED), 0);
        if failing.is_none() {
            assert_eq!(asked(&server, REVOKED), 1);
        }
        let when = format!("{silent:?}, {keys_first}, {failing:?}");
        assert_as_it_was(&paths.data_dir, &before, &when);
        remove(&paths);
    }
}

/// The SDK's progress keeps its last step only, so the step that begins the question may be
/// seen after the end, or never.
#[tokio::test(flavor = "multi_thread")]
async fn the_device_is_compared_also_where_the_exchange_ends_before_its_steps_are_seen() {
    // The server names `PHONE`, as no login by a code has asked it for a device.
    let (got, other) = ("PHONE", "ASKED");
    let another = Err((QrLoginEnd::OtherDevice, false));
    let failed = Err((QrLoginEnd::CancelledThere, false));
    for (device, ends_well, expected) in [
        (other, true, another),
        (other, false, another),
        (got, true, Ok(())),
        (got, false, failed),
    ] {
        for seen in [LoginProgress::SyncingSecrets, LoginProgress::Done] {
            let when = format!("{device}, ends well: {ends_well}, {seen:?}");
            let (server, _state) = server().await;
            let paths = temp_paths("code-unseen");
            let start = Url::parse(&server.url).unwrap();
            let stores = Stores::open(&paths, start, None).await.unwrap();
            let tokens = matrix_sdk::authentication::SessionTokens {
                access_token: "token".to_owned(),
                refresh_token: None,
            };
            let meta = matrix_sdk::SessionMeta {
                user_id: fake::ME.try_into().unwrap(),
                device_id: device.into(),
            };
            let session = OAuthSession {
                client_id: ClientId::new("rat".to_owned()),
                user: UserSession { meta, tokens },
            };
            stores.client.restore_session(session).await.unwrap();
            let ended = if ends_well {
                Ok(())
            } else {
                Err(QRCodeLoginError::LoginFailure {
                    reason: LoginFailureReason::UserCancelled,
                    homeserver: None,
                })
            };
            let (_typed, digits) = unbounded_channel();
            let (_stop, mut stopping) = watch::channel(Stop::No);
            let times = Times {
                named: LONG,
                ..Times::default()
            };
            let over = see_through(
                &stores,
                futures::stream::iter([seen]),
                std::future::ready(ended),
                digits,
                &mut stopping,
                &times,
                &|_| {},
            );
            assert_eq!(over.await, expected, "{when}");
            assert_eq!(asked(&server, "/account/whoami"), 1, "{when}");
            stores
                .abandon(QrLoginEnd::Cancelled, false, &mut stopping, &times)
                .await;
            remove(&paths);
        }
    }
}

/// The SDK asks who logged in before there is a session. Where the server does not say, there
/// is no device to compare, and the failed login does not wait for a second answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_nobody_confirms_is_logged_out_without_a_question_for_its_device() {
    let (server, state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-not-confirmed");
    let phone = phone(&server).await;
    let mode = SecretStoreMode::File;
    let mut run = Run::start(&paths, &server, mode, &keyring, Times::default());
    run.scanned(&phone).await;
    {
        let refused = json!({ "errcode": "M_FORBIDDEN", "error": "x" });
        let mut state = state.lock().unwrap();
        state.said = true;
        state.then = Some(fake::Reply::Status(403, refused.to_string()));
    }
    Run::approve(&server, &state, &[]).await;
    assert_eq!(run.failed().await, QrLoginEnd::Failed.into());
    assert_eq!(asked(&server, "/account/whoami"), 1);
    assert_eq!(asked(&server, REVOKED), 1);
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

/// Only the server's word that it is another device counts: not that it names none, refuses
/// to say or does not answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_kept_unless_the_server_names_another_device() {
    let refused = json!({ "errcode": "M_FORBIDDEN", "error": "x" });
    let keyring = Arc::new(TestKeyring::default());
    for then in [
        who(None),
        fake::Reply::Status(403, refused.to_string()),
        fake::Reply::Never,
    ] {
        let (server, state) = server().await;
        let paths = temp_paths("code-named");
        let phone = phone(&server).await;
        let mode = SecretStoreMode::File;
        let mut run = Run::start(&paths, &server, mode, &keyring, Times::default());
        run.scanned(&phone).await;
        state.lock().unwrap().then = Some(then);
        Run::approve(&server, &state, &[]).await;
        assert_eq!(run.step().await, QrLoginStep::Keys);
        let active = run.ended().await.unwrap_or_else(|end| panic!("{end:?}"));
        assert_eq!(asked(&server, "/account/whoami"), 2);
        assert_eq!(asked(&server, REVOKED), 0);
        assert!(paths.session_file().exists());
        end(&paths, active).await;
        remove(&paths);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_nobody_uses_and_keys_that_do_not_come_end_by_themselves() {
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-times");
    let (server, state) = server().await;
    let patient = |patience: u64, keys: u64| Times {
        patience: Duration::from_millis(patience),
        keys: Duration::from_millis(keys),
        ..Times::default()
    };
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        patient(200, 1),
    );
    run.code().await;
    assert_eq!(run.failed().await, QrLoginEnd::Expired.into());
    assert!(!paths.login_store_dir().exists());

    let phone = phone(&server).await;
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        patient(60_000, 200),
    );
    run.scanned(&phone).await;
    Run::approve(&server, &state, &["/devices/"]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    // It had its tokens: it is logged out.
    assert_eq!(run.failed().await, QrLoginEnd::Unreachable.into());
    assert_eq!(asked(&server, REVOKED), 1);
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

/// Continuwuity by default lets one address make thirty requests a minute without a
/// login, and a device that waits for the other asks every second.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_says_slow_down_is_asked_again_and_the_login_goes_on() {
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-slow-down");
    let (server, state) = server().await;
    let phone = phone(&server).await;
    let start = || {
        Run::start(
            &paths,
            &server,
            SecretStoreMode::File,
            &keyring,
            Times::default(),
        )
    };
    let mut run = start();
    let code = run.code().await;
    // More of them in a row than the app's other requests are tried.
    state.lock().unwrap().slow_down = 4;
    while state.lock().unwrap().slow_down > 0 {
        assert!(!run.task.is_finished(), "too many requests ended it");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (digits, _phone) = scan(&phone, &code);
    assert_eq!(run.step().await, QrLoginStep::Scanned);
    run.typed.send(digits.await.unwrap()).unwrap();
    assert!(matches!(run.step().await, QrLoginStep::Approve { .. }));
    run.stop.send_replace(Stop::Cancel);
    assert_eq!(run.failed().await.end, QrLoginEnd::Cancelled);

    // One that goes on saying so ends it, and is named.
    let mut run = start();
    run.code().await;
    state.lock().unwrap().slow_down = usize::MAX;
    assert_eq!(run.failed().await, QrLoginEnd::TooManyRequests.into());
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_it_is_told_before_anything_is_written() {
    let (server, state) = server().await;
    state.lock().unwrap().no_device_grant = true;
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-not-offered");
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    assert!(run.steps.recv().await.is_none());
    assert_eq!(run.failed().await, QrLoginEnd::NotOffered.into());
    assert!(everything_in(&paths.data_dir).is_empty());
    remove(&paths);
}

#[test]
fn a_login_goes_on_only_at_an_address_as_safe_as_the_one_it_began_at() {
    let url = |text: &str| Url::parse(text).unwrap();
    let elsewhere = url("https://matrix.example.org");
    let here = url("http://127.0.0.1:6167");
    assert!(may_go_on(&elsewhere, &url("https://other.example.org")));
    assert!(may_go_on(&here, &url("http://localhost:6167")));
    assert!(may_go_on(&here, &elsewhere));
    assert!(!may_go_on(&here, &url("http://matrix.example.org")));
    for refused in [
        "http://matrix.example.org",
        "http://127.0.0.1:6167",
        "https://127.0.0.1",
        "https://127.8.8.8",
        "https://localhost:8448",
        "https://LOCALHOST.",
        "https://matrix.localhost",
        "https://[::1]",
        "https://[::ffff:127.0.0.1]",
        "https://0.0.0.0",
        "ftp://matrix.example.org",
    ] {
        assert!(!may_go_on(&elsewhere, &url(refused)), "{refused}");
    }
}

/// The same server by a name that plain http is not let through for.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_the_other_device_leads_to_an_unsafe_address_ends_before_its_approval() {
    let (server, _state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-led-away");
    let phone = phone_at(&server.url.replace("127.0.0.1", "0.0.0.0")).await;
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    let code = run.code().await;
    let (digits, _phone) = scan(&phone, &code);
    assert_eq!(run.step().await, QrLoginStep::Scanned);
    run.typed.send(digits.await.unwrap()).unwrap();
    // No step more: the person is not told to approve it.
    assert!(run.steps.recv().await.is_none());
    let failed = run.failed().await;
    assert_eq!(failed.end, QrLoginEnd::BadAddress);
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

/// The SDK asks the homeserver the other device names before our own look at it.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_began_over_https_sends_nothing_over_plain_http() {
    let (server, _state) = server().await;
    let versions = format!("{}/_matrix/client/versions", server.url);
    let made = |start: &str| http_client(&Url::parse(start).unwrap()).build().unwrap();
    let elsewhere = made("https://matrix.example.org");
    assert!(elsewhere.get(&versions).send().await.is_err());
    assert!(server.requests().is_empty());
    let here = made(&server.url);
    assert!(here.get(&versions).send().await.is_ok());
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_leads_to_plain_http_is_told_and_not_asked_there() {
    const WELL_KNOWN: &str = "/.well-known/matrix/client";
    let (plain, _state) = server().await;
    let settings = json!({ "m.homeserver": { "base_url": plain.url } });
    let elsewhere = format!("{}{WELL_KNOWN}", plain.url);
    let named = move || fake::Reply::Json(settings.to_string());
    let moved = move || fake::Reply::Moved(elsewhere.clone());
    let answers: [Box<dyn Fn() -> fake::Reply + Send + Sync>; 2] =
        [Box::new(named), Box::new(moved)];
    for answer in answers {
        let answer = move |request: &fake::Request| {
            Some(match request.path.as_str() {
                WELL_KNOWN => answer(),
                _ => fake::Reply::Status(404, "{}".to_owned()),
            })
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let front = Front::of(&server).await;
        let offered = offered(&front.url, Times::default().request).await;
        assert_eq!(offered, Err(QrLoginEnd::NeedsHttps));
        assert!(plain.requests().is_empty(), "{:?}", plain.requests());
    }
}

/// A server elsewhere names this machine as the place to end its login at.
#[tokio::test]
async fn the_token_of_a_login_elsewhere_is_not_sent_to_this_machine() {
    let here = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("https://{}/oauth/revoke", here.local_addr().unwrap());
    let times = Times {
        log_out: Duration::from_secs(5),
        ..Times::default()
    };
    for (start, sent) in [
        ("https://matrix.example.org", false),
        ("http://localhost:6167", true),
    ] {
        let start = Url::parse(start).unwrap();
        let way_out = WayOut {
            http: revoking_client(&start).unwrap(),
            start,
            plain_http: false,
            at: Some(Url::parse(&at).unwrap()),
            client_id: "client".into(),
            kind: "refresh_token",
            token: Zeroizing::new("token".into()),
        };
        let (_stop, mut stopping) = watch::channel(Stop::Cancel);
        let came = tokio::select! {
            biased;
            _ = here.accept() => true,
            gone = way_out.log_out(out_of_time(&mut stopping, &times)) => {
                assert!(!gone);
                false
            }
        };
        assert_eq!(came, sent);
    }
}

/// A login typed with `http://` ends over it as well; no other does, and none on this
/// machine that did not begin here.
#[test]
fn a_token_goes_over_plain_http_only_where_its_login_did() {
    let (elsewhere, here) = ("http://matrix.example.org", "http://localhost:6167");
    let secure = "https://matrix.example.org";
    let account = "http://account.example.org/revoke";
    for (start, plain_http, at, told) in [
        (elsewhere, true, account, true),
        (elsewhere, true, "https://account.example.org/revoke", true),
        (elsewhere, true, "http://127.0.0.1:8080/revoke", false),
        (elsewhere, true, "http://localhost/revoke", false),
        (elsewhere, true, "https://127.0.0.1/revoke", false),
        (elsewhere, false, account, false),
        (secure, false, account, false),
        (secure, false, "https://account.example.org/revoke", true),
        (here, true, "http://127.0.0.1:8080/revoke", true),
    ] {
        let (start, at) = (Url::parse(start).unwrap(), Url::parse(at).unwrap());
        assert_eq!(may_be_told(&start, plain_http, &at), told, "{start} {at}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_is_sent_only_to_the_address_the_server_named() {
    let (server, state) = server().await;
    let paths = temp_paths("code-moved");
    let keyring = Arc::new(TestKeyring::default());
    let phone = phone(&server).await;
    let mode = SecretStoreMode::File;
    let mut run = Run::start(&paths, &server, mode, &keyring, Times::default());
    run.scanned(&phone).await;
    Run::approve(&server, &state, &["/devices/"]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    state.lock().unwrap().moved = Some((REVOKED, "/elsewhere"));
    run.stop.send_replace(Stop::Cancel);
    let ended = run.failed().await;
    assert_eq!(asked(&server, "/elsewhere"), 0);
    assert_eq!(asked(&server, REVOKED), 1);
    assert_eq!(ended.left, Left::Device);
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_earlier_login_left_is_deleted_or_the_login_does_not_begin() {
    use std::os::unix::fs::PermissionsExt;
    let (server, _state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let paths = temp_paths("code-leftover");
    let left = paths.login_store_dir();
    std::fs::create_dir_all(left.join("inner")).unwrap();
    std::fs::write(left.join("inner/keys"), b"of before").unwrap();
    std::fs::write(left.join(CRYPTO_DB), b"not a database").unwrap();
    let locked = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(left.join("inner"), mode).unwrap();
    };
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } != 0 {
        locked(0o500);
        let mut run = Run::start(
            &paths,
            &server,
            SecretStoreMode::File,
            &keyring,
            Times::default(),
        );
        assert!(run.steps.recv().await.is_none());
        assert_eq!(run.failed().await, QrLoginEnd::Leftover.into());
        assert!(left.join("inner/keys").exists());
        locked(0o700);
        std::fs::write(left.join(CRYPTO_DB), b"not a database").unwrap();
    }
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    run.code().await;
    assert!(!left.join("inner").exists());
    run.stop.send_replace(Stop::Cancel);
    assert_eq!(run.failed().await.end, QrLoginEnd::Cancelled);
    // A logout takes one away too.
    std::fs::create_dir_all(&left).unwrap();
    clear_with(&paths, None, &*keyring).await;
    assert!(!left.exists());
    remove(&paths);
}

/// A keyring that does something the first time a passphrase is written: then the login
/// has everything, and nothing has moved yet.
struct Then<F: Fn() + Send + Sync> {
    keyring: TestKeyring,
    then: Mutex<Option<F>>,
}

impl<F: Fn() + Send + Sync> KeyringBackend for Then<F> {
    fn is_auto_allowed(&self) -> bool {
        self.keyring.is_auto_allowed()
    }

    async fn read(&self, key: &KeyringKey) -> std::result::Result<Option<String>, KeyringError> {
        self.keyring.read(key).await
    }

    async fn write(&self, key: &KeyringKey, secret: &str) -> std::result::Result<(), KeyringError> {
        if let Some(then) = self.then.lock().unwrap().take() {
            then();
        }
        self.keyring.write(key, secret).await
    }

    async fn delete(&self, key: &KeyringKey) -> std::result::Result<(), KeyringError> {
        self.keyring.delete(key).await
    }
}

/// A login by a code up to its last step, over `keyring`: how it ended.
async fn complete<K: KeyringBackend + 'static>(
    paths: &Paths,
    server: &fake::Server,
    state: &Mutex<State>,
    keyring: &Arc<K>,
) -> std::result::Result<ActiveSession, NotLoggedIn> {
    let phone = phone(server).await;
    let mut run = Run::start(
        paths,
        server,
        SecretStoreMode::Keyring,
        keyring,
        Times::default(),
    );
    run.scanned(&phone).await;
    Run::approve(server, state, &[]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    run.ended().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_the_keyring_does_not_take_is_logged_out_and_changes_nothing() {
    let (server, state) = server().await;
    let open = TestKeyring::default();
    let (paths, _) = profile_with_a_session("code-keyring", SecretStoreMode::Keyring, &open).await;
    let before = everything_in(&paths.data_dir);
    let locked = Arc::new(TestKeyring {
        locked: true,
        entries: Mutex::new(open.entries.lock().unwrap().clone()),
        ..TestKeyring::default()
    });
    let ended = complete(&paths, &server, &state, &locked).await;
    assert_eq!(ended.err(), Some(QrLoginEnd::NotSaved.into()));
    assert_eq!(asked(&server, REVOKED), 1);
    assert_as_it_was(&paths.data_dir, &before, "the keyring is locked");
    assert_eq!(
        *locked.entries.lock().unwrap(),
        *open.entries.lock().unwrap()
    );
    remove(&paths);
}

/// A keyring that keeps what it is given and then never answers, and that takes its time
/// to delete.
#[derive(Default)]
struct Stuck {
    keyring: TestKeyring,
    written: tokio::sync::Notify,
    deletes_in: Duration,
}

impl KeyringBackend for Stuck {
    fn is_auto_allowed(&self) -> bool {
        self.keyring.is_auto_allowed()
    }

    async fn read(&self, key: &KeyringKey) -> std::result::Result<Option<String>, KeyringError> {
        self.keyring.read(key).await
    }

    async fn write(&self, key: &KeyringKey, secret: &str) -> std::result::Result<(), KeyringError> {
        self.keyring.write(key, secret).await?;
        self.written.notify_one();
        std::future::pending().await
    }

    async fn delete(&self, key: &KeyringKey) -> std::result::Result<(), KeyringError> {
        tokio::time::sleep(self.deletes_in).await;
        self.keyring.delete(key).await
    }
}

/// A login by a code up to where `keyring` has its passphrase and does not answer.
async fn stuck(
    paths: &Paths,
    server: &fake::Server,
    state: &Mutex<State>,
    keyring: &Arc<Stuck>,
    times: Times,
) -> Run {
    let phone = phone(server).await;
    let mut run = Run::start(paths, server, SecretStoreMode::Keyring, keyring, times);
    run.scanned(&phone).await;
    Run::approve(server, state, &[]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    tokio::time::timeout(LONG, keyring.written.notified())
        .await
        .expect("nothing was written");
    run
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_stopped_while_the_keyring_does_not_answer_leaves_nothing_in_it() {
    let (server, state) = server().await;
    // Slower than an app that is closing would wait for.
    let keyring = Arc::new(Stuck {
        deletes_in: Duration::from_millis(500),
        ..Stuck::default()
    });
    let times = Times {
        log_out_closing: Duration::from_millis(50),
        ..Times::default()
    };
    let mode = SecretStoreMode::Keyring;
    let (paths, _) = profile_with_a_session("code-stuck", mode, &keyring.keyring).await;
    let entries = keyring.keyring.entries.lock().unwrap().clone();
    let before = everything_in(&paths.data_dir);
    let run = stuck(&paths, &server, &state, &keyring, times).await;
    assert!(*keyring.keyring.entries.lock().unwrap() != entries);
    run.stop.send_replace(Stop::Cancel);
    assert_eq!(run.failed().await, QrLoginEnd::Cancelled.into());
    assert_eq!(asked(&server, REVOKED), 1);
    assert!(*keyring.keyring.entries.lock().unwrap() == entries);
    assert_as_it_was(&paths.data_dir, &before, "the keyring does not answer");
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keyring_that_hangs_holds_up_neither_the_log_out_nor_the_end_of_the_app() {
    let (server, state) = server().await;
    let keyring = Arc::new(Stuck {
        deletes_in: Duration::MAX,
        ..Stuck::default()
    });
    let times = Times {
        log_out: 10 * LONG,
        ..Times::default()
    };
    let paths = temp_paths("code-hangs");
    let run = stuck(&paths, &server, &state, &keyring, times).await;
    run.stop.send_replace(Stop::Cancel);
    until_asked(&server, REVOKED).await;
    run.stop.send_replace(Stop::Quit);
    let ended = tokio::time::timeout(LONG, run.failed()).await;
    assert_eq!(ended.expect("it waits on"), QrLoginEnd::Cancelled.into());
    assert!(!paths.login_store_dir().exists());
    remove(&paths);
}

/// The keyring says that it did not work, but the entry is there: the error came after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_the_keyring_takes_only_half_leaves_nothing_in_it() {
    let (server, state) = server().await;
    let keyring = TestKeyring::default();
    let paths = temp_paths("code-half");
    *keyring.garble_profile.lock().unwrap() = Some(paths.profile.clone());
    let keyring = Arc::new(keyring);
    let ended = complete(&paths, &server, &state, &keyring).await;
    assert_eq!(ended.err(), Some(QrLoginEnd::NotSaved.into()));
    assert_eq!(asked(&server, REVOKED), 1);
    assert!(keyring.entries.lock().unwrap().is_empty());
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_whose_store_cannot_take_its_place_is_logged_out_and_the_old_one_stays() {
    let (server, state) = server().await;
    let open = TestKeyring::default();
    let (paths, old_key) =
        profile_with_a_session("code-in-the-way", SecretStoreMode::Keyring, &open).await;
    let entries = open.entries.lock().unwrap().clone();
    let before = everything_in(&paths.data_dir);
    // The place for the old store is taken at the last moment.
    let taken = paths.data_dir.join("store.previous.1");
    let place = taken.clone();
    let keyring = Arc::new(Then {
        keyring: open,
        then: Mutex::new(Some(move || std::fs::create_dir(&place).unwrap())),
    });
    let ended = complete(&paths, &server, &state, &keyring).await;
    assert_eq!(ended.err(), Some(QrLoginEnd::NotSaved.into()));
    // Its stores are closed by then: it is logged out all the same.
    assert_eq!(asked(&server, REVOKED), 1);
    std::fs::remove_dir(&taken).unwrap();
    assert_as_it_was(
        &paths.data_dir,
        &before,
        "the old store cannot be set aside",
    );
    assert_eq!(*keyring.keyring.entries.lock().unwrap(), entries);
    assert_eq!(identity_in(&paths, &keyring.keyring, "OLD").await, old_key);
    remove(&paths);
}

/// After the old store moved there is no way back, as for every login: it stays whole
/// where it is, with its keyring entry, and nothing of the new one is left.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_whose_store_does_not_open_in_its_place_leaves_the_old_one_whole_set_aside() {
    let (server, state) = server().await;
    let open = TestKeyring::default();
    let (paths, old_key) =
        profile_with_a_session("code-damaged", SecretStoreMode::Keyring, &open).await;
    let entries = open.entries.lock().unwrap().clone();
    let store = paths.login_store_dir();
    let keyring = Arc::new(Then {
        keyring: open,
        then: Mutex::new(Some(move || {
            let damaged = store.join("damaged");
            std::fs::write(&damaged, vec![b'x'; 8192]).unwrap();
            std::fs::rename(damaged, store.join(CACHE_DBS[1])).unwrap();
        })),
    });
    let ended = complete(&paths, &server, &state, &keyring).await;
    assert_eq!(ended.err(), Some(QrLoginEnd::NotSaved.into()));
    assert_eq!(asked(&server, REVOKED), 1);
    for gone in [
        paths.login_store_dir(),
        paths.store_dir(),
        paths.session_file(),
        paths.search_dir(),
    ] {
        assert!(!gone.exists(), "{gone:?}");
    }
    assert_eq!(*keyring.keyring.entries.lock().unwrap(), entries);
    let aside = set_aside(&paths);
    assert_eq!(identity_in(&aside, &keyring.keyring, "OLD").await, old_key);
    // The next login finds a profile it can use.
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let next = commit_fresh_session(&paths, logged_in("NEXT").await, &options, &keyring.keyring);
    end(&paths, next.await.unwrap()).await;
    remove(&paths);
}

/// Its name is all that is missing when the app is closed: the login counts, and the app
/// does not wait for the server.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_is_closing_does_not_wait_for_the_name_of_the_device() {
    let (server, state) = server().await;
    let paths = temp_paths("code-name");
    let keyring = Arc::new(TestKeyring::default());
    let times = Times {
        rename: 10 * LONG,
        ..Times::default()
    };
    let phone = phone(&server).await;
    let mode = SecretStoreMode::File;
    let mut run = Run::start(&paths, &server, mode, &keyring, times);
    run.scanned(&phone).await;
    Run::approve(&server, &state, &[]).await;
    assert_eq!(run.step().await, QrLoginStep::Keys);
    // The other device asks for this one there, too, before it sends the keys.
    let name = "PUT /_matrix/client/v3/devices/";
    state.lock().unwrap().silent.push(name);
    let named = tokio::time::timeout(LONG, async {
        while !server
            .requests()
            .iter()
            .any(|request| format!("{} {}", request.method, request.path).starts_with(name))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    named.await.expect("it was not named");
    run.stop.send_replace(Stop::Quit);
    let active = tokio::time::timeout(LONG, run.ended()).await;
    end(&paths, active.expect("it waits on").expect("no login")).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_place_for_the_old_store_no_code_is_made() {
    let (server, _state) = server().await;
    let keyring = Arc::new(TestKeyring::default());
    let (paths, _) = profile_with_a_session("code-no-room", SecretStoreMode::File, &keyring).await;
    for n in 1..=crate::storage::ASIDE_MOST {
        std::fs::create_dir(aside_dir(&paths, n)).unwrap();
    }
    let mut run = Run::start(
        &paths,
        &server,
        SecretStoreMode::File,
        &keyring,
        Times::default(),
    );
    assert!(run.steps.recv().await.is_none());
    assert_eq!(run.failed().await, QrLoginEnd::NoRoomAside.into());
    assert!(read_saved(&DISK, &paths).is_some());
    remove(&paths);
}

/// The SDK puts a message it did not expect into its error whole, and the other device
/// can send the account's private keys at any time.
#[test]
fn what_the_other_device_sent_never_gets_into_what_is_said_or_logged() {
    let keys = r#"{"type":"m.login.secrets","cross_signing":{"master_key":"PRIVATEmaster",
        "user_signing_key":"PRIVATEuser","self_signing_key":"PRIVATEself"},
        "backup":{"algorithm":"m.megolm_backup.v1.curve25519-aes-sha2",
        "key":"UFJJVkFURSBiYWNrdXAga2V5LCAzMiBieXRlcyBsb24","backup_version":"PRIVATEversion"}}"#;
    let message: QrAuthMessage = serde_json::from_str(keys).unwrap();
    assert!(matches!(message, QrAuthMessage::LoginSecrets(_)));
    let reason: LoginFailureReason = serde_json::from_str(r#""PRIVATEreason""#).unwrap();
    let errors = [
        QRCodeLoginError::UnexpectedMessage {
            expected: "m.login.protocol_accepted",
            received: Box::new(message),
        },
        QRCodeLoginError::LoginFailure {
            reason,
            homeserver: Some("https://PRIVATE.example.org".to_owned()),
        },
        QRCodeLoginError::SecureChannel(SecureChannelError::SecureChannelMessage {
            expected: "LoginOk",
            received: "PRIVATEwords".to_owned(),
        }),
    ];
    let ends = [
        QrLoginEnd::NoCommonWay,
        QrLoginEnd::Failed,
        QrLoginEnd::Failed,
    ];
    for (err, expected) in errors.iter().zip(ends) {
        let end = end_of(err);
        assert_eq!(end, expected);
        let step = QrLoginStep::Ended {
            end,
            left: Left::Nothing,
        };
        let said = format!("{end:?} {step:?} {}", crate::logsafe::kind(err));
        assert!(!said.contains("PRIVATE"), "{said}");
        assert!(!said.contains("UFJJVkFURSBi"), "{said}");
    }
    let ended = end_of(&QRCodeLoginError::SecureChannel(
        SecureChannelError::InvalidCheckCode,
    ));
    assert_eq!(ended, QrLoginEnd::WrongDigits);
}

#[test]
fn the_app_registers_for_the_device_code_and_for_the_browser_that_renews_the_login() {
    let metadata: serde_json::Value = metadata().unwrap().deserialize_as_unchecked().unwrap();
    assert_eq!(metadata["redirect_uris"], json!(["http://127.0.0.1/"]));
    let grants = metadata["grant_types"].as_array().unwrap();
    for grant in [
        "authorization_code",
        "urn:ietf:params:oauth:grant-type:device_code",
    ] {
        assert!(grants.contains(&grant.into()), "{grants:?}");
    }
    assert_eq!(metadata["client_name"], "matrix-rat");
}

// ----- through the worker -------------------------------------------------------------

/// The worker on an empty profile, at its login screen.
async fn worker(paths: &Paths) -> (MatrixHandle, MatrixEventRx) {
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let first = tokio::time::timeout(LONG, events.recv()).await;
    assert!(matches!(first, Ok(Some(MatrixEvent::NeedLogin { .. }))));
    (handle, events)
}

/// The next step of the login `request`; nothing else is said while it goes on.
async fn told(events: &mut MatrixEventRx, request: u64) -> QrLoginStep {
    let next = tokio::time::timeout(LONG, events.recv()).await;
    match next.expect("nothing is said").expect("the worker is gone") {
        MatrixEvent::LoginQr { request: of, step } if of == request => step,
        other => panic!("not a step of the login: {other:?}"),
    }
}

/// The login `request` up to its code, scanned by `phone`: the digits it shows.
async fn worker_scanned(
    handle: &MatrixHandle,
    events: &mut MatrixEventRx,
    server: &fake::Server,
    phone: &Client,
    request: u64,
) -> u8 {
    handle.send(MatrixCmd::LoginQr {
        request,
        homeserver: server.url.clone(),
    });
    let QrLoginStep::Code(code) = told(events, request).await else {
        panic!("not a code");
    };
    let (digits, _) = scan(phone, &code.0);
    assert_eq!(told(events, request).await, QrLoginStep::Scanned);
    digits.await.unwrap()
}

/// What the worker says until it is gone.
async fn until_gone(events: &mut MatrixEventRx) -> Vec<MatrixEvent> {
    let mut said = Vec::new();
    while let Some(event) = tokio::time::timeout(LONG, events.recv())
        .await
        .expect("the worker does not end")
    {
        said.push(event);
    }
    said
}

/// Waits for the session, however it comes.
async fn in_session(events: &mut MatrixEventRx) {
    loop {
        match tokio::time::timeout(LONG, events.recv()).await {
            Ok(Some(MatrixEvent::LoggedIn { user_id })) => {
                assert_eq!(user_id, fake::ME);
                return;
            }
            Ok(Some(
                event @ (MatrixEvent::NeedLogin { .. }
                | MatrixEvent::Blocked { .. }
                | MatrixEvent::LoginFailed(_)
                | MatrixEvent::LoginQr { .. }),
            )) => panic!("no session: {event:?}"),
            Ok(Some(_)) => {}
            Ok(None) => panic!("the worker is gone"),
            Err(_) => panic!("nothing is said"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_worker_logs_in_by_a_code_and_its_next_start_opens_the_session() {
    let (server, state) = server().await;
    let paths = temp_paths("code-worker");
    let phone = phone(&server).await;
    let (handle, mut events) = worker(&paths).await;
    let digits = worker_scanned(&handle, &mut events, &server, &phone, 7).await;
    // Typed for a login of before: they are not this one's.
    handle.send(MatrixCmd::LoginQrDigits {
        request: 6,
        digits: (digits + 1) % 100,
    });
    handle.send(MatrixCmd::LoginQrDigits { request: 7, digits });
    assert_eq!(
        told(&mut events, 7).await,
        QrLoginStep::approve("ABCD-EFGH")
    );
    Run::approve(&server, &state, &[]).await;
    assert_eq!(told(&mut events, 7).await, QrLoginStep::Keys);
    in_session(&mut events).await;
    handle.send(MatrixCmd::Shutdown);
    until_gone(&mut events).await;
    assert_eq!(asked(&server, REVOKED), 0);

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    in_session(&mut events).await;
    handle.send(MatrixCmd::Shutdown);
    until_gone(&mut events).await;
    remove(&paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_by_a_code_that_is_stopped_gives_the_worker_back_and_closing_logs_the_device_out() {
    let (server, state) = server().await;
    let paths = temp_paths("code-worker-stopped");
    let phone = phone(&server).await;
    let (handle, mut events) = worker(&paths).await;
    let cancelled = QrLoginStep::Ended {
        end: QrLoginEnd::Cancelled,
        left: Left::Nothing,
    };
    // Stopped by the user: said once nothing of it is left, and the next one begins.
    worker_scanned(&handle, &mut events, &server, &phone, 1).await;
    handle.send(MatrixCmd::CancelLogin);
    assert_eq!(told(&mut events, 1).await, cancelled);
    assert!(!paths.login_store_dir().exists());
    let digits = worker_scanned(&handle, &mut events, &server, &phone, 2).await;
    handle.send(MatrixCmd::LoginQrDigits { request: 2, digits });
    assert_eq!(
        told(&mut events, 2).await,
        QrLoginStep::approve("ABCD-EFGH")
    );
    Run::approve(&server, &state, &["/devices/"]).await;
    assert_eq!(told(&mut events, 2).await, QrLoginStep::Keys);
    // The app is closed while the keys come: the worker ends when the device is gone.
    handle.send(MatrixCmd::Shutdown);
    let said = until_gone(&mut events).await;
    assert!(
        matches!(&said[..], [MatrixEvent::LoginQr { request: 2, step }] if *step == cancelled),
        "{said:?}"
    );
    assert_eq!(asked(&server, REVOKED), 1);
    assert!(!paths.login_store_dir().exists());
    assert!(!paths.store_dir().exists());
    assert!(!paths.session_file().exists());
    remove(&paths);
}
