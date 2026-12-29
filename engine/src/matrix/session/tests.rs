use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::{AuthSession, Client};

use super::closing::{close_stores, open_in, until_closed};
use super::saved::{DiskSessionFile, read_saved, saved_key};
use super::set_aside::{aside_for, move_aside_store};
use super::stores::offline_client;
use super::{OnDisk, on_disk};
use crate::matrix::auth::{
    ActiveSession, ReauthDecision, ReauthKind, ReauthTarget, verify_reauth_identity,
};
use crate::matrix::keyring::{
    KeyringBackend, KeyringError, KeyringKey, SecretStoreMode, resolve_passphrase,
};
use crate::paths::Paths;

/// The tests run the disk steps in place.
pub(super) const DISK: OnDisk = OnDisk(());

#[derive(Default)]
pub(super) struct TestKeyring {
    pub auto_allowed: bool,
    pub locked: bool,
    pub unavailable: bool,
    /// Reads fail, writes do not (a keyring that answers some calls and not others).
    pub fail_reads: bool,
    /// Writes to the entries of this profile keep something else and fail (a
    /// keyring that breaks half way through a write).
    pub garble_profile: Mutex<Option<String>>,
    /// The same for the entries of stores set aside (`<profile>/store.previous.…`).
    pub garble_set_asides: std::sync::atomic::AtomicBool,
    pub entries: Mutex<HashMap<KeyringKey, String>>,
}

impl KeyringBackend for TestKeyring {
    fn is_auto_allowed(&self) -> bool {
        self.auto_allowed
    }

    async fn read(&self, key: &KeyringKey) -> std::result::Result<Option<String>, KeyringError> {
        if self.unavailable || self.fail_reads {
            return Err(KeyringError::Unavailable("bus unavailable".into()));
        }
        if self.locked {
            return Err(KeyringError::Locked("keyring locked".into()));
        }
        Ok(self.entries.lock().unwrap().get(key).cloned())
    }

    async fn write(&self, key: &KeyringKey, secret: &str) -> std::result::Result<(), KeyringError> {
        if self.unavailable {
            return Err(KeyringError::Unavailable("bus unavailable".into()));
        }
        if self.locked {
            return Err(KeyringError::Locked("keyring locked".into()));
        }
        let set_aside = self
            .garble_set_asides
            .load(std::sync::atomic::Ordering::Relaxed)
            && key.profile.contains("/store.previous.");
        if set_aside || self.garble_profile.lock().unwrap().as_deref() == Some(key.profile.as_str())
        {
            self.entries
                .lock()
                .unwrap()
                .insert(key.clone(), "garbled".into());
            return Err(KeyringError::Failed("write broke off".into()));
        }
        self.entries
            .lock()
            .unwrap()
            .insert(key.clone(), secret.to_owned());
        Ok(())
    }

    async fn delete(&self, key: &KeyringKey) -> std::result::Result<(), KeyringError> {
        if self.unavailable {
            return Err(KeyringError::Unavailable("bus unavailable".into()));
        }
        if self.locked {
            return Err(KeyringError::Locked("keyring locked".into()));
        }
        self.entries.lock().unwrap().remove(key);
        Ok(())
    }
}

pub(super) fn temp_paths(tag: &str) -> Paths {
    let root = crate::matrix::test_folder(&format!("sess-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "test".into(),
    };
    paths.create_dirs().unwrap();
    paths
}

/// A disk step runs on the blocking threads, not on the thread of the async code
/// that waits for it; one that panics panics where it was awaited, as it would have
/// in place.
#[tokio::test]
async fn disk_steps_run_off_the_async_thread_and_their_panics_come_back() {
    let here = std::thread::current().id();
    let there = on_disk(|_| std::thread::current().id()).await;
    assert_ne!(here, there);
    let failed = tokio::spawn(on_disk(|_| -> u8 { panic!("a step that fails") })).await;
    assert!(failed.is_err_and(|err| err.is_panic()));
}

#[test]
fn reauth_identity_decisions() {
    assert_eq!(
        verify_reauth_identity("@alice:hs", "DEV1", Some("@alice:hs"), Some("DEV1"), true),
        ReauthDecision::KeepStore
    );
    assert!(matches!(
        verify_reauth_identity("@alice:hs", "DEV1", Some("@alice:hs"), None, true),
        ReauthDecision::ReplaceStore { .. }
    ));
    for other in [Some("@bob:hs"), Some("@alice:hs2"), Some("@Alice:hs"), None] {
        assert_eq!(
            verify_reauth_identity("@alice:hs", "DEV1", other, Some("DEV1"), true),
            ReauthDecision::OtherAccount,
            "{other:?}"
        );
    }
    assert!(matches!(
        verify_reauth_identity("@alice:hs", "DEV1", Some("@alice:hs"), Some("DEV2"), true),
        ReauthDecision::ReplaceStore { .. }
    ));
    assert!(matches!(
        verify_reauth_identity("@alice:hs", "DEV1", Some("@alice:hs"), Some("DEV1"), false),
        ReauthDecision::ReplaceStore { .. }
    ));
}

pub(super) const OFFLINE: &str = "http://127.0.0.1:1";

pub(super) fn password_session_of(user: &str, device: &str, token: &str) -> MatrixSession {
    use matrix_sdk::SessionMeta;
    use matrix_sdk::authentication::SessionTokens;
    MatrixSession {
        meta: SessionMeta {
            user_id: user.try_into().unwrap(),
            device_id: device.into(),
        },
        tokens: SessionTokens {
            access_token: token.into(),
            refresh_token: None,
        },
    }
}

/// A client that has just logged in as `device`, in memory, as after a login.
pub(super) async fn logged_in(device: &str) -> Client {
    logged_in_as("@alice:localhost", device).await
}

/// The account and device of [`logged_in`], as a logout names them.
pub(super) fn logged_in_target(device: &str) -> ReauthTarget {
    ReauthTarget {
        homeserver: OFFLINE.into(),
        user_id: "@alice:localhost".into(),
        device_id: device.into(),
        kind: ReauthKind::Password,
        client_id: None,
    }
}

/// As [`logged_in`], of the account `user`.
pub(super) async fn logged_in_as(user: &str, device: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(OFFLINE)
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(password_session_of(
            user,
            device,
            "tok_secret",
        )))
        .await
        .unwrap();
    client
}

/// Ends `active` as the worker ends a session ([`super::close`]), and makes sure the files
/// of its stores are closed: the SDK closes them on the blocking threads after the
/// client is gone, and its own tasks may hold the client longer, so a store moved,
/// damaged or deleted after a bare `drop` can still be written to (`open_in`).
pub(super) async fn end(paths: &Paths, active: ActiveSession) {
    assert!(
        close_stores(active.client, &paths.store_dir()).await,
        "the stores stayed open"
    );
}

/// Does `work` as an earlier start of the app would have: on a runtime of its own,
/// which is gone when this returns, and with it all the SDK had begun there. For a
/// profile that is compared file by file afterwards: [`end`] cannot tell that one of
/// the SDK's own tasks was just opening one more connection to a store, as no file is
/// open yet (`open_in`). It opens all the same, a moment later, and as long as it is
/// there, so is a journal beside the database.
pub(super) fn at_an_earlier_start<T: Send>(work: impl AsyncFnOnce() -> T + Send) -> T {
    let start = || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        // Then the runtime is dropped, which waits for what runs on its blocking
        // threads and lets nothing begin there any more.
        runtime.block_on(work())
    };
    let ended =
        tokio::task::block_in_place(|| std::thread::scope(|threads| threads.spawn(start).join()));
    ended.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Sets the store aside as a login does.
pub(super) fn set_aside_now(paths: &Paths) -> bool {
    move_aside_store(
        &DISK,
        paths,
        aside_for(&DISK, paths).unwrap().as_deref(),
        None,
    )
    .unwrap()
}

/// The identity key of the device whose store is in `paths`, opened with what its
/// session file holds (or names in `keyring`), as a start would open it.
pub(super) async fn identity_in(paths: &Paths, keyring: &TestKeyring, device: &str) -> String {
    let saved = read_saved(&DISK, paths).expect("a session file with the store");
    let target = saved.auth.target(&saved.homeserver);
    assert_eq!(target.device_id, device);
    let mut file = DiskSessionFile(paths.session_file());
    // Read where it is, moved nowhere.
    let mode = if saved.passphrase.is_some() {
        SecretStoreMode::File
    } else {
        SecretStoreMode::Keyring
    };
    let resolved = resolve_passphrase(
        mode,
        saved.passphrase.as_deref(),
        &saved_key(&saved, &paths.profile),
        keyring,
        &mut file,
    )
    .await
    .expect("the passphrase of the store");
    let client = offline_client(paths, OFFLINE, &resolved.passphrase, false)
        .await
        .expect("the store opens");
    client
        .restore_session(AuthSession::Matrix(password_session_of(
            &target.user_id,
            device,
            "inspect",
        )))
        .await
        .unwrap();
    let key = client.encryption().ed25519_key().await.unwrap();
    assert!(close_stores(client, &paths.store_dir()).await);
    key
}

/// Whether a file in the store folder of `paths` is open in this process.
pub(super) async fn store_open(paths: &Paths) -> Option<bool> {
    let store = paths.store_dir();
    on_disk(move |disk| open_in(disk, &store)).await
}

/// Whether the stores of `held`, a client that somebody still holds, are closed for
/// good: it can no longer use them, and none of their files stays open. (One may be
/// open for a moment even now: a connection that one of the SDK's own tasks was just
/// opening, see [`until_closed`].)
pub(super) async fn closed_while_held(paths: &Paths, held: &Client) -> bool {
    let token = matrix_sdk_base::StateStoreDataKey::SyncToken;
    let refused = held.state_store().get_kv_data(token).await.is_err();
    refused && until_closed(&paths.store_dir()).await
}

/// The client that a step which stopped had opened, held as the SDK's own tasks may.
pub(super) fn still_held(held: &std::sync::Mutex<Option<Client>>) -> Client {
    let client = crate::locks::lock_or_recover(held).take();
    client.expect("the stores were opened")
}

/// Said by a test that tells which files are open by `/proc`, where there is none.
pub(super) fn no_proc() {
    eprintln!("skipped: without /proc what is open cannot be told");
}

/// Makes the folder `dir` with something in it that cannot be deleted until a moment
/// after what this gives back is polled: a folder closed to writing, with a file in it
/// open, in place of the journal that a late connection makes beside a database just
/// deleted. `None`, and no folder, where what is open cannot be told.
pub(super) fn held_a_moment(dir: &Path) -> Option<impl Future<Output = ()> + use<>> {
    use std::os::unix::fs::PermissionsExt;
    if !Path::new("/proc/self/fd").exists() {
        eprintln!("skipped: without /proc what is open cannot be told");
        return None;
    }
    let inner = dir.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("file"), b"x").unwrap();
    let open = std::fs::File::open(inner.join("file")).unwrap();
    let mode = move |mode| std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(mode));
    mode(0o500).unwrap();
    Some(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Gone already where every folder can be written to, as for root.
        let _ = mode(0o700);
        drop(open);
    })
}
