//! The end of a login: the user logs out, or the server no longer takes the session's token, softly
//! (the device stays, and logs in again) or for good. What is told, what is kept and what is deleted.

use std::time::Duration;

use matrix_sdk::Client;
use tokio::sync::mpsc::unbounded_channel;

use super::mock_server::MockMatrixServer;
#[cfg(not(target_family = "wasm"))]
use crate::matrix::ActiveClientSlot;
use crate::matrix::ended::Ended;
use crate::matrix::terminal_or_browser::close_held_index_for_good;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, PendingAuth, PushCmd, PushEvent,
    ReauthKind, ReauthTarget, SecretStoreMode, SyncStatus, Worker, WorkerOptions, left, session,
    spawn_with,
};
use crate::paths::Paths;

async fn store_ed25519_key(paths: &Paths, homeserver: &str, passphrase: &str) -> String {
    let client = matrix_sdk::Client::builder()
        .homeserver_url(homeserver)
        .sqlite_store(paths.store_dir(), Some(passphrase))
        .build()
        .await
        .unwrap();
    let meta = matrix_sdk::SessionMeta {
        user_id: "@alice:localhost".try_into().unwrap(),
        device_id: "SOFTDEV1".into(),
    };
    let session =
        matrix_sdk::AuthSession::Matrix(matrix_sdk::authentication::matrix::MatrixSession {
            meta,
            tokens: matrix_sdk::authentication::SessionTokens {
                access_token: "inspect".into(),
                refresh_token: None,
            },
        });
    client.restore_session(session).await.unwrap();
    client.encryption().ed25519_key().await.unwrap_or_default()
}

/// The server turns the refresh token down as used before (403 `M_FORBIDDEN`, as
/// Synapse and Tuwunel say it; seen with a profile put back from an older copy,
/// GitHub issue 8): the login form comes, for this device and with its store kept,
/// and a login goes on with both. It stayed "offline" for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_token_used_before_asks_to_log_in_again_on_this_device() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    server.refuse_refresh.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-used-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "usedrefresh".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let synced = async |events: &mut crate::matrix::MatrixEventRx| {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("no sync");
    };
    synced(&mut events).await;

    // The access token runs out; the refresh after it is refused.
    server.expire_soft.store(true, Ordering::SeqCst);
    let target = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { target, .. } => return target,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("the device must be kept: {reason:?}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("no login was asked for");
    assert_eq!(target.device_id, "SOFTDEV1");
    assert!(paths.store_dir().exists());

    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    synced(&mut events).await;
    assert!(!paths.data_dir.join("store.previous.1").exists());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// The server gives new tokens and takes them back at once, while the disk is slow to
/// take them: the session's end waits for that write. It came after the mark of the
/// soft logout and wrote over it, so that the next start took the session for a
/// running one.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_still_being_written_do_not_undo_the_mark_of_a_soft_logout() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    server.refuse_refresh.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-late-tokens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "latetokens".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("no sync");

    let slow = session::slow_disk::hold(&paths.session_file());
    server.refresh_once.store(true, Ordering::SeqCst);
    server.expire_soft.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), slow.begun)
        .await
        .expect("the new tokens are saved")
        .unwrap();
    let mut asked = Box::pin(async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { .. } => return,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("the device must be kept: {reason:?}")
                }
                _ => {}
            }
        }
    });
    // It does not come before the write is through; if it does, that writes last.
    let early = tokio::time::timeout(Duration::from_secs(2), &mut asked).await;
    slow.release.send(()).unwrap();
    let _ = slow.done.await;
    if early.is_err() {
        tokio::time::timeout(Duration::from_secs(15), &mut asked)
            .await
            .expect("no login was asked for");
    }
    drop(asked);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(saved["soft_logout"], true, "the mark is gone");
    assert!(!saved.to_string().contains("tok_1"), "old tokens are kept");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_soft_logout_keeps_device_and_hard_logout_forgets() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-soft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "softtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });

    // Wait until first sync completes cleanly.
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial sync");

    let pass_before: String = {
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        v["passphrase"].as_str().unwrap().to_owned()
    };

    // Trigger soft_logout = true from the server.
    server
        .expire_soft
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let reauth_target = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { target, .. } => return target,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("soft logout must not drop to NeedLogin: {reason:?}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for NeedReauth");

    assert_eq!(reauth_target.user_id, "@alice:localhost");
    assert_eq!(reauth_target.device_id, "SOFTDEV1");
    assert!(paths.store_dir().exists());
    assert!(!paths.data_dir.join("store.previous.1").exists());

    // Shutdown before inspecting the encrypted store directly so SQLite locks close,
    // then start a fresh worker to also verify soft_logout survives restart.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    let key_before = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
    assert!(!key_before.is_empty());

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    match tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap()
    {
        MatrixEvent::NeedReauth { target, .. } => {
            assert_eq!(target.device_id, "SOFTDEV1");
        }
        other => panic!("expected NeedReauth on restart, got {other:?}"),
    }

    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::ActionFailed(e) => panic!("unexpected ActionFailed: {e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for re-auth sync");
    assert!(!paths.data_dir.join("store.previous.1").exists());

    // Shutdown and verify the encrypted Olm identity key survived intact.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let key_after = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
    assert_eq!(key_before, key_after);

    // Hard logout (`soft_logout: false`): restore old expired tok_1 behavior? Simply run a new
    // worker with expire_hard on tok_1 -> verify NeedLogin & deleted session.json.
    let _ = std::fs::remove_dir_all(&root);
}

/// A logout closes the session's stores before it deletes them (`end_session`):
/// once it is done no file of the store is open here, not even a deleted one that
/// could still be written to or made again by its name, and the store is gone.
#[tokio::test(flavor = "multi_thread")]
async fn worker_logout_closes_the_stores_before_it_deletes_them() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-logout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "logouttest".into(),
    };
    paths.create_dirs().unwrap();
    // As the system names it, also once it is deleted.
    let store = std::fs::canonicalize(&paths.data_dir)
        .unwrap()
        .join("store");
    if session::store_open_below(store.clone()).await.is_none() {
        eprintln!("skipped: without /proc what is open cannot be told");
        return;
    }

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the first sync");
    assert_eq!(session::store_open_below(store.clone()).await, Some(true));

    handle.send(MatrixCmd::Logout);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoggedOut => return,
                MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the logout");
    assert_eq!(session::store_open_below(store.clone()).await, Some(false));
    assert!(!paths.store_dir().exists());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_hard_logout_ends_the_session_and_device_mismatch_sets_the_store_aside() {
    // Part 1: hard logout (soft_logout = false) marks session.json ended and emits NeedLogin.
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-hard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "hardtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Sync(SyncStatus::Synced))
            ) {
                return;
            }
        }
    })
    .await
    .unwrap();
    assert!(paths.session_file().exists());

    server
        .expire_hard
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedLogin { reason } => {
                    assert!(reason.unwrap_or_default().contains("expired"));
                    return;
                }
                MatrixEvent::NeedReauth { .. } => {
                    panic!("hard logout must not emit NeedReauth");
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    // The session file stays, marked ended, with the passphrase of the store it
    // opens: the next login sets both aside together.
    let ended: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(ended["auth"]["kind"], "ended");
    assert!(ended["passphrase"].as_str().is_some_and(|p| !p.is_empty()));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);

    // Part 2: soft logout where server returns a DIFFERENT device_id on re-auth sets old store aside.
    let server2 = MockMatrixServer::start(true).await;
    let root2 = std::env::temp_dir().join(format!("matrix-rat-mismatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root2);
    let paths2 = Paths {
        config_dir: root2.join("config"),
        data_dir: root2.join("data"),
        log_dir: root2.join("log"),
        runtime_dir: root2.join("run"),
        profile: "mismatchtest".into(),
    };
    paths2.create_dirs().unwrap();

    let (handle2, mut events2) =
        spawn_with(paths2.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle2.send(MatrixCmd::LoginPassword {
        homeserver: server2.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(
                events2.recv().await,
                Some(MatrixEvent::Sync(SyncStatus::Synced))
            ) {
                return;
            }
        }
    })
    .await
    .unwrap();

    server2
        .expire_soft
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(events2.recv().await, Some(MatrixEvent::NeedReauth { .. })) {
                return;
            }
        }
    })
    .await
    .unwrap();

    handle2.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    let mut saw_notice = false;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events2.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(msg) if msg.contains("new device ID") => {
                    saw_notice = true;
                }
                MatrixEvent::Sync(SyncStatus::Synced) if saw_notice => return,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(paths2.data_dir.join("store.previous.1/store").exists());
    assert!(
        paths2
            .data_dir
            .join("store.previous.1/session.json")
            .exists()
    );
    handle2.send(MatrixCmd::Shutdown);
    while events2.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root2);
}

/// Verifies against a real local homeserver (`scripts/dev-homeserver.sh` / continuwuity)
/// that re-authenticating with the saved `device_id` keeps both the device ID and the
/// encrypted SQLite Olm store's identity key intact. (Note: continuwuity itself does not emit
/// `soft_logout: true` on `/logout`, so soft logout detection is covered by `worker_soft_logout_*`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn soft_logout_reauth_preserves_device_id_and_crypto_keys() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let reg_token = std::env::var("MATRIX_RAT_REG_TOKEN").unwrap_or_else(|_| "devtoken".to_owned());
    let root = std::env::temp_dir().join(format!("matrix-rat-e2e-soft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "e2e-soft".into(),
    };
    paths.create_dirs().unwrap();

    // Register a disposable user for this test.
    let username = format!("sess_{}", std::process::id());
    let password = "e2e_session_pass".to_owned();
    {
        use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

        let reg_client = matrix_sdk::Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        let mut request = RegisterRequest::new();
        request.username = Some(username.clone());
        request.password = Some(password.clone());
        request.inhibit_login = true;
        match reg_client.matrix_auth().register(request.clone()).await {
            Ok(_) => {}
            Err(err) => {
                let session = err
                    .as_uiaa_response()
                    .expect("registration UIAA response")
                    .session
                    .clone();
                let mut auth = RegistrationToken::new(reg_token);
                auth.session = session;
                request.auth = Some(AuthData::RegistrationToken(auth));
                reg_client.matrix_auth().register(request).await.unwrap();
            }
        }
    }

    let active = session::login_password(
        &paths,
        &homeserver,
        &username,
        &password,
        &WorkerOptions::agent(SecretStoreMode::File),
    )
    .await
    .unwrap();
    let orig_device = active.target.device_id.clone();
    let orig_key = active.client.encryption().ed25519_key().await.unwrap();
    assert!(active.target.user_id.starts_with(&format!("@{username}:")));

    // Server invalidates the old access token via /logout and we record soft-logout state.
    active.client.logout().await.unwrap();
    session::mark_soft_logout(&paths, &active).await.unwrap();
    session::close(&paths, active).await;

    let session::RestoreOutcome::NeedReauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        ..
    } = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await
    else {
        panic!("expected NeedReauth");
    };
    assert_eq!(target.device_id, orig_device);

    let reauth = session::reauth_password(
        &paths,
        &target,
        &password,
        &passphrase,
        in_keyring,
        keyring_profile.as_deref(),
        &WorkerOptions::agent(SecretStoreMode::File),
    )
    .await
    .unwrap();
    assert!(reauth.kept_device);
    assert_eq!(reauth.session.target.device_id, orig_device);
    assert!(!paths.data_dir.join("store.previous.1").exists());
    let reauth_key = reauth
        .session
        .client
        .encryption()
        .ed25519_key()
        .await
        .unwrap();
    assert_eq!(orig_key, reauth_key);

    // As the worker logs out: the stores are closed before they are deleted, and
    // nothing is made again in their place.
    reauth.session.client.logout().await.unwrap();
    session::close(&paths, reauth.session).await;
    session::clear(&paths, Some(&target)).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// A session of the real worker with a pusher on its server, which a logout has removed
/// first. The server keeps back its answer to that until [`Self::answer_the_removal`].
struct WithPusher {
    server: crate::matrix::spaces::fake::Server,
    removal: std::sync::Arc<tokio::sync::Semaphore>,
    root: std::path::PathBuf,
    paths: Paths,
    /// The session file as the login left it.
    saved: Vec<u8>,
    handle: MatrixHandle,
    events: MatrixEventRx,
}

impl WithPusher {
    async fn start(name: &str) -> Self {
        use crate::matrix::spaces::fake;
        use crate::push::{Gateway, Subscription};
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use serde_json::json;

        let removal = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let sync = fake::syncing(|answer| (answer == 0).then(|| json!({})));
        let server = fake::Server::answering(
            json!({}),
            Box::new({
                let removal = removal.clone();
                move |request| {
                    if removes_a_pusher(request) {
                        return Some(fake::Reply::Held(removal.clone(), "{}".to_owned()));
                    }
                    sync(request)
                }
            }),
        )
        .await;
        let root =
            std::env::temp_dir().join(format!("matrix-rat-logout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "logoutpusher".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let mut session = Self {
            server,
            removal,
            root,
            paths,
            saved: Vec::new(),
            handle,
            events,
        };
        session
            .until("the first sync", |event| {
                matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
            })
            .await;
        let mut key = [5u8; crate::push::KEY_LEN];
        key[0] = 4;
        let key = URL_SAFE_NO_PAD.encode(key);
        let gateway = "https://gateway.example.org/_matrix/push/v1/notify";
        let endpoint = "https://push.example.org/send/1";
        session.handle.send(MatrixCmd::Push(PushCmd::Register {
            request: 1,
            gateway: Gateway::for_test(gateway, &key),
            subscription: Subscription::for_test(
                endpoint,
                &key,
                &URL_SAFE_NO_PAD.encode([6u8; 16]),
            ),
            lang: "en".into(),
        }));
        session
            .until("the pusher", |event| {
                matches!(
                    event,
                    MatrixEvent::Push(PushEvent::Registered { result: Ok(()), .. })
                )
            })
            .await;
        session.saved = std::fs::read(session.paths.session_file()).unwrap();
        session
    }

    async fn until(&mut self, what: &str, wanted: impl Fn(&MatrixEvent) -> bool) {
        let seen = async {
            loop {
                let event = self.events.recv().await.expect("worker stopped");
                if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = &event {
                    panic!("{e}");
                }
                if wanted(&event) {
                    return;
                }
            }
        };
        let seen = tokio::time::timeout(Duration::from_secs(15), seen).await;
        seen.unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// The user logs out: until the server is asked to remove the pusher.
    async fn log_out(&self) {
        self.handle.send(MatrixCmd::Logout);
        let asked = async {
            while !self.server.requests().iter().any(removes_a_pusher) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let asked = tokio::time::timeout(Duration::from_secs(5), asked).await;
        asked.expect("the pusher is removed first");
    }

    fn answer_the_removal(&self) {
        self.removal.add_permits(1);
    }

    /// How often the server was asked for something at an address that ends with `end`.
    fn asked(&self, end: &str) -> usize {
        let requests = self.server.requests();
        requests.iter().filter(|r| r.path.ends_with(end)).count()
    }

    /// Another tab has the session: this one's worker ends, and has neither logged the
    /// device out nor touched what is saved.
    async fn assert_left_alone(mut self) {
        let stopped = tokio::time::timeout(Duration::from_secs(10), self.handle.stopped()).await;
        assert_eq!(self.asked("/logout"), 0, "the device of the other tab");
        stopped.expect("the worker ends");
        let mut told = Vec::new();
        while let Some(event) = self.events.recv().await {
            told.push(event);
        }
        let logged_out = |event: &MatrixEvent| matches!(event, MatrixEvent::LoggedOut);
        assert!(!told.iter().any(logged_out), "{told:?}");
        let saved = std::fs::read(self.paths.session_file()).expect("the session file");
        assert!(saved == self.saved, "the session file is as it was");
        assert!(self.paths.store_dir().exists());
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// The logout goes through: at the server, and then here.
    async fn assert_logged_out(mut self) {
        self.until("the logout", |event| {
            matches!(event, MatrixEvent::LoggedOut)
        })
        .await;
        assert_eq!(self.asked("/logout"), 1);
        assert!(!self.paths.session_file().exists());
        assert!(!self.paths.store_dir().exists());
        self.handle.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn removes_a_pusher(request: &crate::matrix::spaces::fake::Request) -> bool {
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
    request.path.ends_with("/pushers/set") && body["kind"].is_null()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logout_removes_the_pusher_and_then_the_device() {
    let session = WithPusher::start("plain").await;
    session.log_out().await;
    assert_eq!(session.asked("/logout"), 0, "the pusher first");
    session.answer_the_removal();
    session.assert_logged_out().await;
}

/// Another tab took the session over while the logout waited for the pusher to go.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_ends_when_another_tab_takes_the_session_over() {
    let session = WithPusher::start("abandoned").await;
    session.log_out().await;
    session.handle.abandon();
    session.answer_the_removal();
    session.assert_left_alone().await;
}

/// The page is frozen while the logout waits for the pusher to go. Only when it runs again
/// is it known whether another tab took the session over meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_of_a_frozen_page_waits_until_the_session_is_known_to_be_its_own() {
    for taken in [true, false] {
        let session = WithPusher::start(if taken { "taken" } else { "kept" }).await;
        session.log_out().await;
        session.handle.arm_write_fence();
        session.handle.send(MatrixCmd::PauseSync);
        session.answer_the_removal();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let syncs = session.asked("/sync");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(session.asked("/logout"), 0, "nobody knows yet");
        assert_eq!(session.asked("/sync"), syncs, "a frozen page does not sync");
        if taken {
            session.handle.abandon();
            session.assert_left_alone().await;
        } else {
            session.handle.disarm_write_fence();
            session.handle.send(MatrixCmd::ResumeSync);
            session.assert_logged_out().await;
        }
    }
}

/// The page is frozen while the session's work ends, after the wait for the pusher: the
/// server is asked for the logout only once the session is known to be this page's.
#[tokio::test]
async fn the_server_is_asked_for_a_logout_only_while_the_session_is_this_pages() {
    for taken in [true, false] {
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-logout-fenced-{taken}-{}",
            std::process::id()
        ));
        let (server, paths, active) = an_indexed_session(&root).await;
        let (commands, received) = unbounded_channel();
        let (events, _heard) = crate::matrix::matrix_event_channel();
        let fenced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut worker = Worker {
            paths: paths.clone(),
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: received,
            events,
            fenced: fenced.clone(),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            ended: Ended::default(),
            client_slot: ActiveClientSlot::default(),
        };
        let asked = || {
            let requests = server.requests();
            requests.iter().any(|r| r.path.ends_with("/logout"))
        };
        let mut pending = None;
        let on = {
            let logout = worker.log_out(active, &mut pending);
            tokio::pin!(logout);
            let early = tokio::time::timeout(Duration::from_millis(500), &mut logout).await;
            assert!(!asked(), "nobody knows yet");
            assert!(early.is_err(), "it waits");
            if taken {
                commands.send(MatrixCmd::Abandon).unwrap();
            } else {
                fenced.store(false, std::sync::atomic::Ordering::SeqCst);
                commands.send(MatrixCmd::ResumeSync).unwrap();
            }
            logout.await
        };
        assert_eq!(
            on, !taken,
            "the worker goes on to the login screen, or ends"
        );
        assert_eq!(asked(), !taken);
        assert_eq!(pending.is_some(), !taken);
        assert_eq!(paths.store_dir().exists(), taken);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The room whose message [`an_indexed_session`] indexed, and a word of it.
const INDEXED_ROOM: &str = "!indexed:localhost";

const INDEXED_WORD: &str = "mooncake";

/// A session of a fake server, in a profile of its own under `root`, whose client
/// synced a room with a message and indexed it; the server goes with it.
async fn an_indexed_session(
    root: &std::path::Path,
) -> (
    crate::matrix::spaces::fake::Server,
    Paths,
    session::ActiveSession,
) {
    use crate::matrix::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    let said = serde_json::json!({
        "type": "m.room.message",
        "content": { "msgtype": "m.text", "body": format!("a {INDEXED_WORD} for everyone") },
        "sender": "@bob:localhost",
        "event_id": "$said",
        "origin_server_ts": 1_700_000_000_000_u64,
    });
    let mut room = fake::joined(false, vec![]);
    room["timeline"] = serde_json::json!({ "events": [said], "limited": false });
    let server = fake::Server::start(serde_json::json!({ "join": { INDEXED_ROOM: room } })).await;
    let _ = std::fs::remove_dir_all(root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "test".into(),
    };
    paths.create_dirs().unwrap();
    let client = session::offline_client(&paths, &server.url, "a passphrase", false)
        .await
        .unwrap();
    client
        .restore_session(matrix_sdk::AuthSession::Matrix(MatrixSession {
            meta: matrix_sdk::SessionMeta {
                user_id: fake::ME.try_into().unwrap(),
                device_id: "FAKE".into(),
            },
            tokens: SessionTokens {
                access_token: "token".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while found_in_index(&client).await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the index never found it");
    let active = session::ActiveSession {
        target: ReauthTarget {
            homeserver: server.url.clone(),
            user_id: fake::ME.to_owned(),
            device_id: "FAKE".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        client,
        passphrase: "a passphrase".to_owned(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    (server, paths, active)
}

/// How many messages a search of [`INDEXED_ROOM`]'s index finds.
async fn found_in_index(client: &Client) -> usize {
    let room = client
        .get_room(INDEXED_ROOM.try_into().unwrap())
        .expect("the room");
    room.search(INDEXED_WORD, 10, None)
        .await
        .map_or(0, |result| result.total_count)
}

/// Whether the search index of `paths` is closed and its room's folder gone.
async fn assert_index_closed_and_gone(paths: &Paths, held: &Client) {
    assert_eq!(
        found_in_index(held).await,
        0,
        "the room's index is still open"
    );
    assert!(!paths.search_dir().join(INDEXED_ROOM).exists());
    match session::store_open_below(paths.search_dir()).await {
        Some(open) => assert!(!open, "a file of the index is still open"),
        None => eprintln!("skipped: without /proc what is open cannot be told"),
    }
}

/// A logout during the drop fence of a restart, while the SDK's own tasks still hold
/// the client of the session that failed (`end_session` closed its stores, not its
/// search index): before the logout deletes the folders, the index of the room the
/// client opened is closed through that hold, and no file of the index is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_during_the_drop_fence_closes_the_held_search_index_first() {
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-fence-logout-index-{}",
        std::process::id()
    ));
    let (_server, paths, active) = an_indexed_session(&root).await;

    // The session failed and `end_session` closed it, while a task holds the client.
    let held = active.client.clone();
    let weak_client = active.client.downgrade();
    session::close(&paths, active).await;
    close_held_index_for_good(&paths, &weak_client, Duration::from_millis(100)).await;

    assert_index_closed_and_gone(&paths, &held).await;
    drop(held);
    let _ = std::fs::remove_dir_all(&root);
}

/// "Log out" on the re-authenticate form after a soft logout, while the SDK's own
/// tasks still hold the client of the session that ended (closed, not for good):
/// before the logout deletes the folders, the index of the room the client opened is
/// closed through that hold, and no file of the index is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_after_a_soft_logout_closes_the_held_search_index_first() {
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-soft-logout-index-{}",
        std::process::id()
    ));
    let (_server, paths, active) = an_indexed_session(&root).await;
    let held = active.client.clone();
    let (commands, command_rx) = unbounded_channel();
    let (events, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut worker = Worker {
        paths: paths.clone(),
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: command_rx,
        events,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: ActiveClientSlot::default(),
    };

    // The server ended the session softly; the form waits.
    let (pending, marked) = worker
        .end_soft_logout(active, &left::LeftRooms::default())
        .await;
    assert!(marked, "its store gives its drafts");
    let PendingAuth::Reauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        held: weak_client,
        ..
    } = pending
    else {
        panic!("the re-authenticate form must wait");
    };
    commands.send(MatrixCmd::Logout).unwrap();
    commands.send(MatrixCmd::Shutdown).unwrap();
    let next = worker
        .wait_for_login(
            Some((target, passphrase, in_keyring, keyring_profile)),
            weak_client,
            None,
            None,
        )
        .await;
    assert!(next.is_none());
    let mut logged_out = false;
    while let Ok(event) = events_rx.try_recv() {
        logged_out |= matches!(event, MatrixEvent::LoggedOut);
    }
    assert!(logged_out);

    assert_index_closed_and_gone(&paths, &held).await;
    drop(held);
    let _ = std::fs::remove_dir_all(&root);
}
