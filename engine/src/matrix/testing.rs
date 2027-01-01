//! For the tests of the whole worker: accounts on a homeserver, a folder for a worker, and waiting
//! for what it tells.
//!
//! A server test makes its own accounts ([`new_account`]), so that it can run beside others and
//! needs nothing that is there already. `scripts/dev-homeserver.sh` starts the server;
//! `MATRIX_RAT_TEST_HOMESERVER` and `MATRIX_RAT_TEST_REGISTRATION_TOKEN` name another one than the
//! local one it uses.
//!
//! Where the answer to a command and what the command changed can come in either order, the test
//! waits for both with a [`News`] (`testing/news.rs`).

mod news;

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

use crate::matrix::rooms::tests::asks_for_older;
use crate::matrix::verify::{DeviceTrust, Identity, SetUpOutcome, VerifyCmd, set_up_cross_signing};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, matrix_event_channel, spawn,
};
use crate::paths::Paths;
use crate::rt::JoinHandle;

pub(in crate::matrix) use news::{Listen, News};

/// Creates a new account, so the test never touches the cross-signing keys of an
/// account someone else uses. Needs the server's registration token.
pub(in crate::matrix) async fn register(homeserver: &str, name: &str, password: &str, token: &str) {
    let client = Client::builder()
        .homeserver_url(homeserver)
        .build()
        .await
        .expect("client");
    let mut request = RegisterRequest::new();
    request.username = Some(name.to_owned());
    request.password = Some(password.to_owned());
    // Only the account is needed; the devices come from the logins below.
    request.inhibit_login = true;
    let session = match client.matrix_auth().register(request.clone()).await {
        Ok(_) => return,
        Err(err) => err
            .as_uiaa_response()
            .unwrap_or_else(|| panic!("registration failed: {err}"))
            .session
            .clone(),
    };
    let mut auth = RegistrationToken::new(token.to_owned());
    auth.session = session;
    request.auth = Some(AuthData::RegistrationToken(auth));
    client
        .matrix_auth()
        .register(request)
        .await
        .expect("registration with token");
}

/// [`spawn`], and what the app does beside its worker: an open room that shows nothing is asked
/// for its older messages ([`asks_for_older`] says when a test needs that).
///
/// For a test that opens a room and waits for something sent before its login. One that counts
/// the pages, or looks at what is loaded, asks by itself, so that it knows when.
pub(in crate::matrix) fn spawn_that_asks_for_older(paths: Paths) -> (MatrixHandle, MatrixEventRx) {
    let (handle, mut from_worker) = spawn(paths);
    let (to_test, events) = matrix_event_channel();
    let asks = handle.clone();
    // Ends with the worker, whose end the test then hears as it would without this.
    crate::rt::spawn(async move {
        while let Some(event) = from_worker.recv().await {
            if let Some(ask) = asks_for_older(&event) {
                asks.send(ask);
            }
            if to_test.send(event).is_err() {
                return;
            }
        }
    });
    (handle, events)
}

/// Waits for an event the check accepts, failing on errors.
pub(in crate::matrix) async fn wait_for(
    events: &mut impl Listen,
    what: &str,
    check: impl FnMut(&MatrixEvent) -> bool,
) {
    if !came(events, what, check).await {
        panic!("timed out waiting for {what}");
    }
}

/// As [`wait_for`], but false when it does not come in time: the caller says what
/// it saw instead.
pub(in crate::matrix) async fn came(
    events: &mut impl Listen,
    what: &str,
    check: impl FnMut(&MatrixEvent) -> bool,
) -> bool {
    came_within(events, what, Duration::from_secs(60), check).await
}

/// As [`came`], with a time limit of its own.
pub(in crate::matrix) async fn came_within(
    events: &mut impl Listen,
    what: &str,
    limit: Duration,
    mut check: impl FnMut(&MatrixEvent) -> bool,
) -> bool {
    let wait = events.hear(|event| {
        match event {
            MatrixEvent::LoginFailed(err)
            | MatrixEvent::Error(err)
            | MatrixEvent::ActionFailed(err) => panic!("while waiting for {what}: {err}"),
            MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(err)) => {
                panic!("set-up failed: {err}")
            }
            _ => {}
        }
        check(event).then_some(())
    });
    tokio::time::timeout(limit, wait).await.is_ok()
}

pub(in crate::matrix) fn trace() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
}

pub(in crate::matrix) fn homeserver() -> String {
    std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
}

/// A new account, named after `prefix` and the time. Returns name and password.
pub(in crate::matrix) async fn new_account(prefix: &str) -> (String, String) {
    let token = std::env::var("MATRIX_RAT_TEST_REGISTRATION_TOKEN")
        .unwrap_or_else(|_| "devtoken".to_owned());
    let stamp = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    // (Two programs that start together have the same time.)
    let name = format!("{prefix}{stamp}-{}", std::process::id());
    let password = format!("pw-{stamp}");
    register(&homeserver(), &name, &password, &token).await;
    (name, password)
}

pub(in crate::matrix) fn worker_paths(root: &std::path::Path, device: &str) -> Paths {
    let dir = root.join(device);
    let paths = Paths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        log_dir: dir.join("log"),
        runtime_dir: dir.join("run"),
        profile: device.into(),
    };
    paths.create_dirs().unwrap();
    paths
}

/// Logs a worker in and sets up cross-signing on the new account.
pub(in crate::matrix) async fn first_device(
    root: &std::path::Path,
    name: &str,
    password: &str,
) -> (MatrixHandle, crate::matrix::MatrixEventRx) {
    let (a, mut a_events) = spawn(worker_paths(root, "a"));
    a.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.to_owned(),
        password: password.to_owned().into(),
    });
    // A new account has no cross-signing until asked for it.
    wait_for(
        &mut a_events,
        "no identity on A",
        |e| matches!(e, MatrixEvent::Security(s) if s.identity == Identity::Missing),
    )
    .await;
    a.send(MatrixCmd::Verification(VerifyCmd::SetUp {
        password: Some(password.to_owned().into()),
    }));
    // The two pieces of news may come in either order.
    let (mut set_up, mut verified) = (false, false);
    wait_for(&mut a_events, "set-up and A verified", |e| {
        match e {
            MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done) => set_up = true,
            MatrixEvent::Security(s) => {
                verified = s.device == DeviceTrust::Verified && s.signing_keys;
            }
            _ => {}
        }
        set_up && verified
    })
    .await;
    (a, a_events)
}

/// A plain SDK client logged in to the account, which it sets up cross-signing for,
/// syncing in the background.
pub(in crate::matrix) async fn plain_login(name: &str, password: &str) -> (Client, JoinHandle<()>) {
    let client = another_login(name, password).await;
    assert_eq!(
        set_up_cross_signing(&client, Some(password.to_owned().into())).await,
        SetUpOutcome::Done
    );
    let syncing = syncing(&client);
    (client, syncing)
}

pub(in crate::matrix) fn syncing(client: &Client) -> JoinHandle<()> {
    let client = client.clone();
    tokio::spawn(async move {
        let _ = client.sync(SyncSettings::default()).await;
    })
}

/// A plain SDK client logged in to the account, and no more than that: it has synced once.
pub(in crate::matrix) async fn another_login(name: &str, password: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .expect("client");
    client
        .matrix_auth()
        .login_username(name, password)
        .send()
        .await
        .expect("login");
    client
        .sync_once(SyncSettings::default())
        .await
        .expect("sync");
    client
}

/// The worker `u` accepts the invitations to these rooms.
pub(in crate::matrix) async fn accept_invitations(
    u: &MatrixHandle,
    u_events: &mut crate::matrix::MatrixEventRx,
    rooms: &std::collections::HashSet<String>,
) {
    use std::collections::HashSet;

    use crate::matrix::RoomCategory;

    let mut asked = HashSet::new();
    let mut joined = HashSet::new();
    wait_for(u_events, "the invited one in the rooms", |e| {
        if let MatrixEvent::Rooms(listed) = e {
            for room in listed.iter().filter(|r| rooms.contains(&r.id)) {
                if room.category == RoomCategory::Invite {
                    if asked.insert(room.id.clone()) {
                        u.send(MatrixCmd::Join {
                            room_id: room.id.clone(),
                        });
                    }
                } else {
                    joined.insert(room.id.clone());
                }
            }
        }
        joined.len() == rooms.len()
    })
    .await;
}
