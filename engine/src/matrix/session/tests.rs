use std::collections::HashMap;
use std::sync::Mutex;

use super::*;
use crate::matrix::keyring::KeyringError;

/// The tests run the disk steps in place.
pub(super) const DISK: OnDisk = OnDisk(());

/// A client that has just logged in by the browser, in memory.
async fn logged_in_by_the_browser(refresh_token: &str) -> Client {
    let MatrixSession { meta, mut tokens } =
        password_session_of("@alice:localhost", "DEVICE", "mat_access");
    tokens.refresh_token = Some(refresh_token.to_owned());
    let client = Client::builder()
        .homeserver_url(OFFLINE)
        .build()
        .await
        .unwrap();
    client
        .restore_session(OAuthSession {
            client_id: ClientId::new("the-client".to_owned()),
            user: UserSession { meta, tokens },
        })
        .await
        .unwrap();
    client
}

/// Saved as one with a password, its tokens are never renewed: on matrix.org such a
/// login ends after some minutes.
#[tokio::test]
async fn a_login_by_the_browser_stays_one_on_disk_and_after_a_restart() {
    use matrix_sdk::AuthApi;
    let paths = temp_paths("browser-login-saved");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let client = logged_in_by_the_browser("mar_refresh").await;
    let first = commit_fresh_session(&paths, client, &options, &keyring)
        .await
        .unwrap();
    let by_browser = |active: &ActiveSession| {
        assert!(matches!(active.client.auth_api(), Some(AuthApi::OAuth(_))));
        assert_eq!(active.target.kind, ReauthKind::Browser);
        assert_eq!(active.target.client_id.as_deref(), Some("the-client"));
    };
    by_browser(&first);
    end(&paths, first).await;
    let saved = read_saved(&DISK, &paths).unwrap();
    assert!(matches!(saved.auth, SavedAuth::Browser { .. }));
    let RestoreOutcome::Restored(again) = restore_with(&paths, &options, &keyring).await else {
        panic!("the login by the browser does not open");
    };
    by_browser(&again);
    end(&paths, again).await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// What 1.8 and before made of a login by the browser: it is told by its token, and
/// the browser renews it, with the device and store it has.
#[tokio::test]
async fn a_login_by_the_browser_saved_as_one_with_a_password_is_renewed_in_the_browser() {
    let paths = temp_paths("browser-login-disguised");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let client = logged_in_by_the_browser("mar_refresh").await;
    let first = commit_fresh_session(&paths, client, &options, &keyring)
        .await
        .unwrap();
    end(&paths, first).await;
    let as_with_a_password = |refresh: Option<&str>| {
        let mut session = password_session_of("@alice:localhost", "DEVICE", "token");
        session.tokens.refresh_token = refresh.map(str::to_owned);
        let mut saved = read_saved(&DISK, &paths).unwrap();
        saved.auth = SavedAuth::Password { session };
        std::fs::write(paths.session_file(), serde_json::to_vec(&saved).unwrap()).unwrap();
    };
    as_with_a_password(Some("mar_refresh"));
    let RestoreOutcome::NeedReauth { target, .. } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("its tokens cannot be renewed");
    };
    assert_eq!(target.kind, ReauthKind::Browser);
    assert_eq!(target.device_id, "DEVICE");
    assert_eq!(target.client_id, None);
    assert!(paths.store_dir().exists());
    for refresh in [
        None,
        Some("mcr_refresh"),
        Some("syr_refresh"),
        Some("refresh"),
    ] {
        as_with_a_password(refresh);
        let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await
        else {
            panic!("a login with a password does not open: {refresh:?}");
        };
        assert_eq!(active.target.kind, ReauthKind::Password, "{refresh:?}");
        end(&paths, active).await;
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// With a port in it, Tuwunel's account service refuses to register the app: "scheme
/// is not permitted for this application_type".
#[test]
fn the_app_registers_its_address_on_this_machine_without_the_port() {
    for (waits_at, registered) in [
        ("http://127.0.0.1:20123/", "http://127.0.0.1/"),
        ("http://[::1]:20123/", "http://[::1]/"),
    ] {
        let metadata = browser_metadata(&Url::parse(waits_at).unwrap()).unwrap();
        let metadata: serde_json::Value = metadata.deserialize_as_unchecked().unwrap();
        assert_eq!(metadata["redirect_uris"], serde_json::json!([registered]));
        assert_eq!(metadata["application_type"], "native");
    }
}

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

#[test]
fn legacy_and_reauth_session_json_roundtrip() {
    use matrix_sdk::SessionMeta;
    use matrix_sdk::authentication::SessionTokens;

    let legacy_auth = SavedAuth::Password {
        session: MatrixSession {
            meta: SessionMeta {
                user_id: "@alice:example.org".try_into().unwrap(),
                device_id: "DEV1".into(),
            },
            tokens: SessionTokens {
                access_token: "tok_secret".into(),
                refresh_token: None,
            },
        },
    };
    let legacy_full = Saved {
        homeserver: "https://example.org".into(),
        passphrase: Some("legacy-secret-passphrase".into()),
        soft_logout: false,
        auth: legacy_auth,
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    // Legacy files on disk had no `soft_logout` key at all: verify deserialization without it.
    let mut legacy_val = serde_json::to_value(&legacy_full).unwrap();
    legacy_val.as_object_mut().unwrap().remove("soft_logout");
    let parsed: Saved = serde_json::from_value(legacy_val).unwrap();
    assert!(!parsed.soft_logout);
    assert_eq!(
        parsed.passphrase.as_deref(),
        Some("legacy-secret-passphrase")
    );
    let target = parsed.auth.target(&parsed.homeserver);
    assert_eq!(target.user_id, "@alice:example.org");
    assert_eq!(target.device_id, "DEV1");
    assert_eq!(target.kind, ReauthKind::Password);

    // Soft-logout state drops tokens and omits passphrase when in keyring.
    let soft = Saved {
        homeserver: "https://example.org".into(),
        passphrase: None,
        soft_logout: true,
        auth: SavedAuth::Reauth { target },
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    let encoded = serde_json::to_string(&soft).unwrap();
    assert!(!encoded.contains("passphrase"));
    assert!(!encoded.contains("tok_secret"));
    let decoded: Saved = serde_json::from_str(&encoded).unwrap();
    assert!(decoded.soft_logout);
    assert_eq!(decoded.passphrase, None);
}

#[tokio::test]
async fn restore_migrates_safely_and_preserves_store_when_keyring_locked() {
    let paths = temp_paths("restore-soft-locked");
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    let store_marker = paths.store_dir().join(CRYPTO_DB);
    std::fs::write(&store_marker, b"keep-me").unwrap();
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    let search_marker = paths.search_dir().join("marker");
    std::fs::write(&search_marker, b"keep-search").unwrap();

    let target = ReauthTarget {
        homeserver: "http://127.0.0.1:6167".into(),
        user_id: "@alice:localhost".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Password,
        client_id: None,
    };
    let saved = Saved {
        homeserver: target.homeserver.clone(),
        passphrase: Some("pass-123".into()),
        soft_logout: true,
        auth: SavedAuth::Reauth {
            target: target.clone(),
        },
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    write_saved(&DISK, &paths.session_file(), &saved).unwrap();

    // 1. Restore with Auto migrates passphrase from session.json -> keyring, and returns NeedReauth.
    let mut keyring = TestKeyring {
        auto_allowed: true,
        ..TestKeyring::default()
    };
    match restore_with(
        &paths,
        &WorkerOptions::agent(SecretStoreMode::Auto),
        &keyring,
    )
    .await
    {
        RestoreOutcome::NeedReauth {
            target: got,
            passphrase,
            in_keyring,
            keyring_profile: None,
            reason: None,
        } => {
            assert_eq!(got, target);
            assert_eq!(passphrase, "pass-123");
            assert!(in_keyring);
        }
        _ => panic!("expected NeedReauth"),
    }
    // Passphrase is no longer on disk, now lives in keyring.
    let on_disk: Saved =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(on_disk.passphrase, None);

    // 2. Next start when keyring is locked MUST NOT wipe session.json or store!
    keyring.locked = true;
    match restore_with(
        &paths,
        &WorkerOptions::agent(SecretStoreMode::Auto),
        &keyring,
    )
    .await
    {
        RestoreOutcome::Blocked(Blocked { hold, reason: msg }) => {
            assert_eq!(hold, Hold::Keyring);
            assert!(msg.contains("locked"), "{msg}");
            assert!(msg.contains("kept intact"), "{msg}");
        }
        _ => panic!("expected Blocked when keyring locked"),
    }
    assert!(paths.session_file().exists());
    assert_eq!(std::fs::read(&store_marker).unwrap(), b"keep-me");
    assert_eq!(std::fs::read(&search_marker).unwrap(), b"keep-search");

    // 3. The server ending the session (forget) keeps what opens the store: the
    // session file (marked ended) and the keyring entry. The search index goes.
    keyring.locked = false;
    forget_with(&paths, Some(&target), &keyring).await;
    assert!(paths.session_file().exists());
    assert!(!paths.search_dir().exists());
    assert!(
        keyring
            .entries
            .lock()
            .unwrap()
            .contains_key(&target.keyring_key(&paths.profile))
    );
    // 4. An explicit logout (clear) deletes the session file and the keyring entry.
    clear_with(&paths, Some(&target), &keyring).await;
    assert!(!paths.session_file().exists());
    assert!(
        !keyring
            .entries
            .lock()
            .unwrap()
            .contains_key(&target.keyring_key(&paths.profile))
    );

    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn clear_and_move_aside_remove_search_dir() {
    let paths = temp_paths("clear-search-dir");
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"store").unwrap();
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    std::fs::write(paths.search_dir().join("idx"), b"index").unwrap();

    assert!(set_aside_now(&paths));
    assert!(!paths.store_dir().exists());
    assert!(
        paths
            .data_dir
            .join("store.previous.1/store")
            .join("db")
            .exists()
    );
    assert!(!paths.search_dir().exists());
    // An older build's set-aside folder, whose account is not known: a logout keeps
    // it, as it keeps the one above, which has no session file to name its account.
    std::fs::create_dir_all(paths.data_dir.join("store.previous")).unwrap();

    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    // The list of saved messages and the kept notes are the app's: neither
    // forgetting nor clearing the session touches them. (The app removes them
    // on an explicit logout, told by `MatrixEvent::LoggedOut`.)
    let saved = paths.saved_file();
    let aside = saved.with_file_name("saved.json.damaged");
    let pending = saved.with_file_name("saved.json.new");
    let notes = paths.notes_file();
    for file in [&saved, &aside, &pending, &notes] {
        std::fs::write(file, b"{}").unwrap();
    }
    // What a login by QR code left that was cut short has an account's keys in it.
    let cut_short = paths.login_store_dir();
    std::fs::create_dir_all(&cut_short).unwrap();
    std::fs::write(cut_short.join("db"), b"keys").unwrap();
    let keyring = TestKeyring::default();
    forget_with(&paths, None, &keyring).await;
    assert!(saved.exists() && aside.exists() && pending.exists() && notes.exists());
    clear_with(&paths, None, &keyring).await;
    assert!(saved.exists() && aside.exists() && pending.exists() && notes.exists());
    assert!(!cut_short.exists());
    assert!(!paths.store_dir().exists());
    assert!(paths.data_dir.join("store.previous").exists());
    assert!(paths.data_dir.join("store.previous.1/store/db").exists());
    assert!(!paths.search_dir().exists());

    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

const OFFLINE: &str = "http://127.0.0.1:1";

fn password_session_of(user: &str, device: &str, token: &str) -> MatrixSession {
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
async fn logged_in_as(user: &str, device: &str) -> Client {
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

/// Ends `active` as the worker ends a session ([`close`]), and makes sure the files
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
fn set_aside_now(paths: &Paths) -> bool {
    move_aside_store(
        &DISK,
        paths,
        aside_for(&DISK, paths).unwrap().as_deref(),
        None,
    )
    .unwrap()
}

/// There is no date for a store without a session file, and nothing is wrong with that.
#[test]
fn a_store_without_a_session_file_is_set_aside_without_a_warning() {
    let paths = temp_paths("aside-no-session");
    let session = paths.session_file();
    for (n, with_session) in [(1, false), (2, true)] {
        std::fs::create_dir_all(paths.store_dir()).unwrap();
        if with_session {
            // (One that cannot be read has no place for a date either: that is said.)
            std::fs::write(&session, "damaged").unwrap();
        }
        let log = crate::logging::logged("warn", || assert!(set_aside_now(&paths)));
        assert_eq!(log.contains("could not date"), with_session, "{log}");
        let kept = aside_dir(&paths, n).join("session.json");
        assert_eq!(kept.exists(), with_session);
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The stores set aside stand in the order in which that was done, whatever numbers they
/// have: a number that is free again is given to the next one. Those an older build left
/// have no date, and stand first, by their numbers.
#[tokio::test]
async fn old_queues_stand_in_the_order_they_were_set_aside_in() {
    let paths = temp_paths("aside-order");
    let begin = |device: &str| {
        std::fs::create_dir_all(paths.store_dir()).unwrap();
        let session = serde_json::json!({
            "homeserver": OFFLINE,
            "auth": { "kind": "ended", "target": {
                "homeserver": OFFLINE, "user_id": "@alice:localhost",
                "device_id": device, "kind": "password",
            }},
        });
        std::fs::write(paths.session_file(), session.to_string()).unwrap();
    };
    let order = async || {
        let left = left_queues(&paths, "@alice:localhost").await;
        let devices = left.iter().map(|one| one.name.split('/').next().unwrap());
        devices.map(str::to_owned).collect::<Vec<_>>()
    };
    for device in ["A", "B", "C"] {
        begin(device);
        assert!(set_aside_now(&paths));
    }
    assert_eq!(order().await, ["A", "B", "C"]);
    std::fs::remove_dir_all(aside_dir(&paths, 1)).unwrap();
    begin("D");
    assert!(set_aside_now(&paths));
    assert!(aside_dir(&paths, 1).is_dir(), "the number is given again");
    assert_eq!(order().await, ["B", "C", "D"]);

    // As an older build wrote it.
    let file = aside_dir(&paths, 3).join("session.json");
    write_field(&DISK, &file, "set_aside_at", None).unwrap();
    assert_eq!(order().await, ["C", "B", "D"]);

    // The clock was set back since: the next one is the last all the same.
    let file = aside_dir(&paths, 1).join("session.json");
    let later = Some(9_000_000_000_000_u64.into());
    write_field(&DISK, &file, "set_aside_at", later).unwrap();
    begin("E");
    assert!(set_aside_now(&paths));
    assert_eq!(order().await, ["C", "B", "D", "E"]);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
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

#[tokio::test]
async fn a_store_set_aside_opens_with_the_passphrase_kept_with_it() {
    let paths = temp_paths("aside-opens");
    let keyring = TestKeyring::default();
    let first = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;

    assert!(set_aside_now(&paths));
    assert!(!paths.store_dir().exists() && !paths.session_file().exists());
    let asides = set_aside_paths(&DISK, &paths);
    assert_eq!(asides.len(), 1);
    let aside_file = asides[0].session_file();
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&aside_file).unwrap().permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
    // Opened with the passphrase kept next to it: the same device's keys.
    assert_eq!(identity_in(&asides[0], &keyring, "DEV1").await, identity);

    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn fresh_logins_in_a_row_leave_every_earlier_store_openable() {
    for mode in [SecretStoreMode::File, SecretStoreMode::Keyring] {
        let paths = temp_paths(&format!("aside-row-{mode:?}"));
        let keyring = TestKeyring {
            auto_allowed: true,
            ..TestKeyring::default()
        };
        let options = WorkerOptions::agent(mode);
        let mut identities = Vec::new();
        for device in ["DEV1", "DEV2", "DEV3"] {
            let active = commit_fresh_session(&paths, logged_in(device).await, &options, &keyring)
                .await
                .unwrap();
            assert_eq!(active.in_keyring, mode == SecretStoreMode::Keyring);
            identities.push(active.client.encryption().ed25519_key().await.unwrap());
            end(&paths, active).await;
        }
        // The first two are set aside, numbered, each with what opens it; their
        // keyring entries stayed.
        let asides = set_aside_paths(&DISK, &paths);
        assert_eq!(asides.len(), 2, "{mode:?}");
        assert!(asides[0].data_dir.ends_with("store.previous.1"));
        assert!(asides[1].data_dir.ends_with("store.previous.2"));
        assert_eq!(
            identity_in(&asides[0], &keyring, "DEV1").await,
            identities[0]
        );
        assert_eq!(
            identity_in(&asides[1], &keyring, "DEV2").await,
            identities[1]
        );
        assert_eq!(identity_in(&paths, &keyring, "DEV3").await, identities[2]);
        if mode == SecretStoreMode::Keyring {
            assert_eq!(keyring.entries.lock().unwrap().len(), 3);
        }
        // A logout deletes them all, with their keyring entries.
        clear_with(&paths, None, &keyring).await;
        assert!(set_aside_paths(&DISK, &paths).is_empty());
        assert!(keyring.entries.lock().unwrap().is_empty(), "{mode:?}");
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

#[tokio::test]
async fn a_new_login_of_the_same_device_keeps_the_old_passphrase_with_the_old_store() {
    // The keyring entry of the old store is the new login's too: its passphrase goes
    // into an entry of the set-aside store's own before the entry is taken over. A
    // login that keeps its passphrase in a file takes over no entry: the old one
    // stays as it is, and nothing moves out of the keyring.
    for keyring_for_the_new in [true, false] {
        let paths = temp_paths(&format!("aside-same-key-{keyring_for_the_new}"));
        let keyring = TestKeyring {
            auto_allowed: true,
            ..TestKeyring::default()
        };
        let first = commit_fresh_session(
            &paths,
            logged_in("DEV1").await,
            &WorkerOptions::agent(SecretStoreMode::Keyring),
            &keyring,
        )
        .await
        .unwrap();
        let identity = first.client.encryption().ed25519_key().await.unwrap();
        end(&paths, first).await;
        let mode = if keyring_for_the_new {
            SecretStoreMode::Keyring
        } else {
            SecretStoreMode::File
        };
        let second = commit_fresh_session(
            &paths,
            logged_in("DEV1").await,
            &WorkerOptions::agent(mode),
            &keyring,
        )
        .await
        .unwrap();
        end(&paths, second).await;
        let asides = set_aside_paths(&DISK, &paths);
        assert_eq!(asides.len(), 1);
        let kept = read_saved(&DISK, &asides[0]).unwrap();
        assert!(kept.passphrase.is_none());
        let own_entry = KeyringKey::new(paths.profile.clone(), "@alice:localhost", "DEV1");
        if keyring_for_the_new {
            let aside_entry = saved_key(&kept, &paths.profile);
            assert!(
                aside_entry
                    .profile
                    .starts_with(&format!("{}/store.previous.1-", paths.profile)),
                "{}",
                aside_entry.profile
            );
            assert_eq!(
                (aside_entry.user_id.as_str(), aside_entry.device_id.as_str()),
                ("@alice:localhost", "DEV1")
            );
            assert_eq!(keyring.entries.lock().unwrap().len(), 2);
        } else {
            assert!(kept.keyring_profile.is_none());
            assert_eq!(
                keyring.entries.lock().unwrap().keys().collect::<Vec<_>>(),
                [&own_entry]
            );
        }
        assert_eq!(identity_in(&asides[0], &keyring, "DEV1").await, identity);
        // A logout takes the copy with the store: the same account's.
        clear_with(&paths, None, &keyring).await;
        assert!(set_aside_paths(&DISK, &paths).is_empty());
        assert!(keyring.entries.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

/// A passphrase that moves from the session file into the keyring (the user went
/// from `file` back to `keyring`) does not write over the entry a store set aside
/// still opens with: that store gets an entry of its own first, at a start and at a
/// login again of the same device.
#[tokio::test]
async fn a_passphrase_moving_into_the_keyring_keeps_the_entry_of_a_store_set_aside() {
    for at_login_again in [false, true] {
        let paths = temp_paths(&format!("aside-into-keyring-{at_login_again}"));
        let keyring = TestKeyring::default();
        let in_keyring = WorkerOptions::agent(SecretStoreMode::Keyring);
        let in_file = WorkerOptions::agent(SecretStoreMode::File);
        let first = commit_fresh_session(&paths, logged_in("DEV1").await, &in_keyring, &keyring)
            .await
            .unwrap();
        let earlier = first.client.encryption().ed25519_key().await.unwrap();
        end(&paths, first).await;
        // A login with passphrases in files takes over no entry: the store set
        // aside still names the profile's own.
        let second = commit_fresh_session(&paths, logged_in("DEV1").await, &in_file, &keyring)
            .await
            .unwrap();
        let newer = second.client.encryption().ed25519_key().await.unwrap();
        let passphrase = second.passphrase.clone();
        end(&paths, second).await;
        assert!(
            read_saved(&DISK, &set_aside_paths(&DISK, &paths)[0])
                .unwrap()
                .keyring_profile
                .is_none()
        );
        if at_login_again {
            let active = commit_preserved_reauth(
                &paths,
                Login::of(&logged_in("DEV1").await).unwrap(),
                &passphrase,
                false,
                None,
                &in_keyring,
                &keyring,
                None,
                &Saving::default(),
            )
            .await
            .unwrap();
            assert!(active.in_keyring);
            end(&paths, active).await;
        } else {
            let RestoreOutcome::Restored(active) =
                restore_with(&paths, &in_keyring, &keyring).await
            else {
                panic!("the session does not restore");
            };
            assert!(active.in_keyring);
            assert_eq!(
                active.client.encryption().ed25519_key().await.unwrap(),
                newer
            );
            end(&paths, active).await;
        }
        assert_eq!(
            identity_in(&set_aside_paths(&DISK, &paths)[0], &keyring, "DEV1").await,
            earlier
        );
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

/// A login that cannot put the old passphrase back into the entry it took (the
/// keyring broke off half way) keeps the copy, and the old store names it: the store
/// still opens.
#[tokio::test]
async fn a_login_not_kept_keeps_the_only_copy_of_the_old_passphrase() {
    let paths = temp_paths("aside-undo-broke");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    *keyring.garble_profile.lock().unwrap() = Some(paths.profile.clone());
    assert!(
        commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
            .await
            .is_err()
    );
    *keyring.garble_profile.lock().unwrap() = None;
    assert!(
        set_aside_paths(&DISK, &paths).is_empty(),
        "the store stayed in place"
    );
    assert_eq!(identity_in(&paths, &keyring, "DEV1").await, identity);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// With `auto`, a login over the same device whose copy of the old passphrase cannot
/// go into the keyring keeps its own passphrase in its file and writes over nothing:
/// the old passphrase stays in its entry, never in a file, and the store set aside
/// opens with it.
#[tokio::test]
async fn an_auto_login_that_cannot_copy_the_old_key_writes_it_into_no_file() {
    let paths = temp_paths("aside-auto-no-copy");
    let keyring = TestKeyring {
        auto_allowed: true,
        ..TestKeyring::default()
    };
    let options = WorkerOptions::agent(SecretStoreMode::Auto);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    assert!(first.in_keyring);
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let entry = logged_in_target("DEV1").keyring_key(&paths.profile);
    let old = keyring
        .entries
        .lock()
        .unwrap()
        .get(&entry)
        .cloned()
        .unwrap();
    keyring
        .garble_set_asides
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let second = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    assert!(!second.in_keyring);
    end(&paths, second).await;
    keyring
        .garble_set_asides
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let aside = &set_aside_paths(&DISK, &paths)[0];
    let kept = read_saved(&DISK, aside).unwrap();
    assert!(
        kept.passphrase.is_none(),
        "the old passphrase went into a file"
    );
    assert!(kept.keyring_profile.is_none());
    assert_eq!(
        keyring.entries.lock().unwrap().get(&entry).cloned(),
        Some(old)
    );
    assert_eq!(identity_in(aside, &keyring, "DEV1").await, identity);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// Saves of a running session name the entry it has, also when its session file
/// cannot be read just then.
#[tokio::test]
async fn saves_of_a_running_session_keep_the_name_of_its_entry() {
    let paths = temp_paths("aside-saves-keep-entry");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let session = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let active = ActiveSession {
        keyring_profile: Some("test/store.previous.1-00".into()),
        ..session
    };
    std::fs::remove_file(paths.session_file()).unwrap();
    save_tokens(
        &paths,
        &active.client,
        &active.passphrase,
        active.in_keyring,
        active.keyring_profile.as_deref(),
        (),
    )
    .await
    .unwrap();
    assert_eq!(
        read_saved(&DISK, &paths)
            .unwrap()
            .keyring_profile
            .as_deref(),
        Some("test/store.previous.1-00")
    );
    std::fs::remove_file(paths.session_file()).unwrap();
    mark_soft_logout(&paths, &active).await.unwrap();
    assert_eq!(
        read_saved(&DISK, &paths)
            .unwrap()
            .keyring_profile
            .as_deref(),
        Some("test/store.previous.1-00")
    );
    end(&paths, active).await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A logout of a session whose passphrase is in its file deletes no keyring entry
/// for it: the entry by the profile's name may be what a store set aside (one whose
/// session file cannot be read just now) opens with.
#[tokio::test]
async fn a_logout_deletes_no_entry_its_session_does_not_use() {
    let paths = temp_paths("aside-logout-file");
    let keyring = TestKeyring::default();
    let first = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::Keyring),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, first).await;
    let second = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, second).await;
    let aside = set_aside_paths(&DISK, &paths).remove(0);
    let kept = std::fs::read(aside.session_file()).unwrap();
    std::fs::write(aside.session_file(), b"{ cut short").unwrap();
    clear_with(&paths, Some(&logged_in_target("DEV1")), &keyring).await;
    assert_eq!(keyring.entries.lock().unwrap().len(), 1, "its entry stays");
    std::fs::write(aside.session_file(), kept).unwrap();
    assert!(!identity_in(&aside, &keyring, "DEV1").await.is_empty());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A new login over a session without a store whose passphrase was in its file
/// deletes no keyring entry: the entry by that session's name is not one it used.
#[tokio::test]
async fn a_login_deletes_no_entry_the_session_it_replaces_did_not_use() {
    let paths = temp_paths("fresh-file-entry");
    let keyring = TestKeyring::default();
    let old_target = logged_in_target("DEV0");
    let old_entry = old_target.keyring_key(&paths.profile);
    keyring
        .entries
        .lock()
        .unwrap()
        .insert(old_entry.clone(), "not the old session's".into());
    let old = Saved {
        homeserver: OFFLINE.into(),
        passphrase: Some("in-the-file".into()),
        soft_logout: false,
        auth: SavedAuth::Reauth { target: old_target },
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    write_saved(&DISK, &paths.session_file(), &old).unwrap();
    assert!(!paths.store_dir().exists());
    let active = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::Keyring),
        &keyring,
    )
    .await
    .unwrap();
    assert_eq!(
        keyring
            .entries
            .lock()
            .unwrap()
            .get(&old_entry)
            .map(String::as_str),
        Some("not the old session's")
    );
    end(&paths, active).await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store whose folder cannot be read just now is not taken for one without keys:
/// the start waits ("Try again"), and a login again changes nothing.
#[tokio::test]
async fn a_store_that_cannot_be_read_is_not_taken_for_one_without_keys() {
    use std::os::unix::fs::PermissionsExt;
    let paths = temp_paths("store-unreadable");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    let store = paths.store_dir();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Where the folder can be read all the same (as root), there is nothing to test.
    if std::fs::metadata(store.join(CRYPTO_DB)).is_err() {
        assert!(store_has_keys(&DISK, &paths).is_err());
        match restore_with(&paths, &options, &keyring).await {
            RestoreOutcome::Blocked(Blocked { hold, .. }) => {
                assert_eq!(hold, Hold::Unreadable);
            }
            _ => panic!("expected the start to wait"),
        }
    }
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(store_has_keys(&DISK, &paths).unwrap());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store that cannot be moved leaves no empty `store.previous.<n>` behind, and a
/// link that leads nowhere takes a damaged-cache name as a folder would.
#[test]
fn places_are_taken_only_for_what_moved_into_them() {
    use std::os::unix::fs::PermissionsExt;
    let paths = temp_paths("aside-place-left");
    let store = paths.store_dir();
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join(CRYPTO_DB), b"keys").unwrap();
    std::fs::write(store.join(CACHE_DBS[0]), b"cache").unwrap();
    // A folder without write rights cannot be moved to another (its '..' changes).
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500)).unwrap();
    let aside = aside_for(&DISK, &paths).unwrap().unwrap();
    let moved = move_aside_store(&DISK, &paths, Some(&aside), None);
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    if moved.is_err() {
        assert!(!aside.exists(), "an empty place was left");
    }
    if moved.is_ok() {
        // As root the move works: put it back for the rest.
        std::fs::rename(aside.join("store"), &store).unwrap();
        let _ = std::fs::remove_dir_all(&aside);
    }
    std::os::unix::fs::symlink(paths.data_dir.join("nowhere"), damaged_cache_dir(&paths, 1))
        .unwrap();
    let caches = move_caches_aside(&DISK, &paths).expect("the caches are set aside");
    assert_eq!(caches.dir, damaged_cache_dir(&paths, 2));
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The way back to an earlier store, done by hand, swaps it with the newer one: the
/// newer one's session file, now in `store.previous.1`, names the profile's own
/// keyring entry. A later login of the same device, which takes that entry, first
/// gives it an entry of its own, which is not the one the earlier store has.
#[tokio::test]
async fn a_login_after_a_store_was_swapped_back_by_hand_keeps_both_openable() {
    let paths = temp_paths("aside-swapped");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let mut identities = Vec::new();
    for _ in 0..2 {
        let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
            .await
            .unwrap();
        identities.push(active.client.encryption().ed25519_key().await.unwrap());
        end(&paths, active).await;
    }
    // The earlier store and the newer one change places.
    let aside = aside_dir(&paths, 1);
    let swap = paths.data_dir.join("swap");
    for name in ["store", "session.json"] {
        std::fs::rename(paths.data_dir.join(name), &swap).unwrap();
        std::fs::rename(aside.join(name), paths.data_dir.join(name)).unwrap();
        std::fs::rename(&swap, aside.join(name)).unwrap();
    }
    let earlier_entry = read_saved_key(&DISK, &paths).unwrap();
    assert_ne!(earlier_entry.profile, paths.profile);
    let third = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, third).await;
    // The newer store (in .1) has an entry of its own now; the earlier one (now in
    // .2) keeps its entry.
    let newer = read_saved(&DISK, &set_aside_paths(&DISK, &paths)[0]).unwrap();
    assert!(newer.keyring_profile.is_some());
    assert_ne!(saved_key(&newer, &paths.profile), earlier_entry);
    assert_eq!(
        read_saved_key(&DISK, &set_aside_paths(&DISK, &paths)[1]).unwrap(),
        earlier_entry
    );
    assert_eq!(
        identity_in(&set_aside_paths(&DISK, &paths)[1], &keyring, "DEV1").await,
        identities[0]
    );
    assert_eq!(
        identity_in(&set_aside_paths(&DISK, &paths)[0], &keyring, "DEV1").await,
        identities[1]
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store set aside by a login of the same device, moved back by hand as docs/SETTINGS.md
/// says, opens with the passphrase in its own keyring entry, also after its tokens
/// are saved again.
#[tokio::test]
async fn a_store_moved_back_by_hand_opens_with_its_own_keyring_entry() {
    let paths = temp_paths("aside-moved-back");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let second = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, second).await;
    // The newer store goes elsewhere; the set-aside one takes its place.
    let elsewhere = paths.data_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::rename(paths.store_dir(), elsewhere.join("store")).unwrap();
    std::fs::rename(paths.session_file(), elsewhere.join("session.json")).unwrap();
    let aside = aside_dir(&paths, 1);
    std::fs::rename(aside.join("store"), paths.store_dir()).unwrap();
    std::fs::rename(aside.join("session.json"), paths.session_file()).unwrap();
    for _ in 0..2 {
        let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await
        else {
            panic!("the store moved back does not open");
        };
        assert_eq!(
            active.client.encryption().ed25519_key().await.unwrap(),
            identity
        );
        save_tokens(
            &paths,
            &active.client,
            &active.passphrase,
            active.in_keyring,
            active.keyring_profile.as_deref(),
            (),
        )
        .await
        .unwrap();
        assert!(read_saved(&DISK, &paths).unwrap().keyring_profile.is_some());
        end(&paths, active).await;
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A login again of a store moved back by hand keeps the entry the restore (or the
/// soft logout) found it naming, even where its session file can no longer tell:
/// the profile's own entry, which opens the newer store moved elsewhere, is not
/// written over.
#[tokio::test]
async fn a_login_again_keeps_the_entry_its_session_was_found_naming() {
    let paths = temp_paths("reauth-carried-entry");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let second = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, second).await;
    let own_entry = logged_in_target("DEV1").keyring_key(&paths.profile);
    let newer_passphrase = keyring.entries.lock().unwrap().get(&own_entry).cloned();
    // The newer store goes elsewhere; the set-aside one takes its place.
    let elsewhere = paths.data_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::rename(paths.store_dir(), elsewhere.join("store")).unwrap();
    std::fs::rename(paths.session_file(), elsewhere.join("session.json")).unwrap();
    let aside = aside_dir(&paths, 1);
    std::fs::rename(aside.join("store"), paths.store_dir()).unwrap();
    std::fs::rename(aside.join("session.json"), paths.session_file()).unwrap();
    let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await else {
        panic!("the store moved back does not open");
    };
    mark_soft_logout(&paths, &active).await.unwrap();
    end(&paths, active).await;
    let RestoreOutcome::NeedReauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        ..
    } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("the soft logout asks for no login again");
    };
    assert!(keyring_profile.is_some());
    // The session file cannot be read by the time the login again is done.
    std::fs::write(paths.session_file(), b"{ cut short").unwrap();
    let again = finish_reauth(
        &paths,
        logged_in("DEV1").await,
        &target,
        &passphrase,
        in_keyring,
        keyring_profile.as_deref(),
        &options,
        &keyring,
    )
    .await
    .unwrap();
    assert!(again.kept_device);
    assert_eq!(
        again
            .session
            .client
            .encryption()
            .ed25519_key()
            .await
            .unwrap(),
        identity
    );
    assert_eq!(again.session.keyring_profile, keyring_profile);
    end(&paths, again.session).await;
    assert_eq!(
        keyring.entries.lock().unwrap().get(&own_entry).cloned(),
        newer_passphrase,
        "the newer store's entry is not written over"
    );
    assert_eq!(
        read_saved(&DISK, &paths).unwrap().keyring_profile,
        keyring_profile
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The passphrase a new login would write over cannot be read: the login stops, and
/// the old store, its session file and its entry are as they were.
#[tokio::test]
async fn a_login_that_cannot_read_the_passphrase_it_would_replace_changes_nothing() {
    let paths = temp_paths("aside-unread");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let entries = keyring.entries.lock().unwrap().clone();
    let failing = TestKeyring {
        fail_reads: true,
        entries: Mutex::new(entries.clone()),
        ..TestKeyring::default()
    };
    let err = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &failing)
        .await
        .err()
        .expect("the login stops");
    assert!(format!("{err:#}").contains("Nothing was changed"));
    assert_eq!(*failing.entries.lock().unwrap(), entries);
    assert!(set_aside_paths(&DISK, &paths).is_empty());
    assert_eq!(identity_in(&paths, &keyring, "DEV1").await, identity);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A logout deletes the stores set aside of its own account only: those of another
/// account, and one whose account is not known, stay with their keyring entries.
#[tokio::test]
async fn a_logout_keeps_the_stores_set_aside_of_other_accounts() {
    let paths = temp_paths("aside-accounts");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let mut identities = Vec::new();
    for (user, device) in [
        ("@alice:localhost", "DEV1"),
        ("@bob:localhost", "DEV2"),
        ("@bob:localhost", "DEV4"),
    ] {
        let active =
            commit_fresh_session(&paths, logged_in_as(user, device).await, &options, &keyring)
                .await
                .unwrap();
        identities.push(active.client.encryption().ed25519_key().await.unwrap());
        end(&paths, active).await;
    }
    // Set aside: alice's DEV1 (1) and bob's DEV2 (2); and one without a session file.
    std::fs::create_dir_all(aside_dir(&paths, 3).join("store")).unwrap();
    assert_eq!(own_earlier_stores(&paths, "@alice:localhost").await, 1);
    assert_eq!(own_earlier_stores(&paths, "@bob:localhost").await, 1);
    assert_eq!(keyring.entries.lock().unwrap().len(), 3);

    clear_with(&paths, None, &keyring).await;
    assert!(!paths.store_dir().exists() && !paths.session_file().exists());
    assert!(!aside_dir(&paths, 2).exists());
    assert!(aside_dir(&paths, 3).join("store").exists());
    let left: Vec<KeyringKey> = keyring.entries.lock().unwrap().keys().cloned().collect();
    assert_eq!(
        left,
        [KeyringKey::new(&paths.profile, "@alice:localhost", "DEV1")]
    );
    // Alice's store still opens, with its keys.
    let asides = set_aside_paths(&DISK, &paths);
    assert!(asides[0].data_dir.ends_with("store.previous.1"));
    assert_eq!(
        identity_in(&asides[0], &keyring, "DEV1").await,
        identities[0]
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store folder without its crypto database (or with an empty one) is not opened:
/// the SDK would make a new one, with new identity keys for the saved device
/// (C8-3). The start is blocked, and nothing is made or deleted.
#[tokio::test]
async fn a_store_without_its_keys_is_not_opened() {
    let paths = temp_paths("no-crypto");
    let keyring = TestKeyring::default();
    let active = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, active).await;
    let crypto = paths.store_dir().join(CRYPTO_DB);
    // The SDK's own name: a store it made has it, with something in it.
    assert!(std::fs::metadata(&crypto).unwrap().len() > 0);
    for empty in [false, true] {
        let _ = std::fs::remove_file(&crypto);
        if empty {
            std::fs::write(&crypto, b"").unwrap();
        }
        let outcome = restore_with(
            &paths,
            &WorkerOptions::agent(SecretStoreMode::File),
            &keyring,
        )
        .await;
        let RestoreOutcome::Blocked(Blocked { hold, reason }) = outcome else {
            panic!("opened a store without its keys (empty: {empty})");
        };
        assert_eq!(hold, Hold::Unusable);
        assert!(reason.contains("no encryption keys"), "{reason}");
        // Nothing made in its place, nothing taken away.
        assert_eq!(std::fs::metadata(&crypto).is_ok(), empty);
        assert!(paths.session_file().exists());
        assert!(paths.store_dir().exists());
    }
    // A login again of the same device does not keep it either: it is set aside.
    assert_eq!(
        verify_reauth_identity(
            "@alice:hs",
            "DEV1",
            Some("@alice:hs"),
            Some("DEV1"),
            store_has_keys(&DISK, &paths).unwrap()
        ),
        ReauthDecision::ReplaceStore {
            reason: "local store no longer exists"
        }
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn a_profile_a_newer_matrix_rat_marked_is_neither_opened_nor_changed() {
    let paths = temp_paths("newer-format");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    // A login marks the profile as this build's.
    let ours = std::fs::read_to_string(format_file(&paths)).unwrap();
    assert_eq!(
        format::read(Some(&ours)),
        format::Found::Usable { due: false }
    );
    // A profile of an older build (no mark) gets one at its first good start.
    std::fs::remove_file(format_file(&paths)).unwrap();
    let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await else {
        panic!("the profile of an older build does not open");
    };
    end(&paths, active).await;
    assert_eq!(std::fs::read_to_string(format_file(&paths)).unwrap(), ours);

    let newer = r#"{"format":99,"since":"9.1.0"}"#;
    std::fs::write(format_file(&paths), newer).unwrap();
    let session = std::fs::read(paths.session_file()).unwrap();
    let outcome = restore_with(&paths, &options, &keyring).await;
    // Newer is said only by the mark's check, before anything is read or opened.
    let RestoreOutcome::Blocked(Blocked { hold, reason }) = outcome else {
        panic!("opened a profile a newer matrix-rat marked");
    };
    assert_eq!(hold, Hold::Newer);
    assert!(reason.contains("use matrix-rat 9.1.0 or newer"), "{reason}");
    // Nothing written over.
    assert_eq!(std::fs::read(paths.session_file()).unwrap(), session);
    assert_eq!(std::fs::read_to_string(format_file(&paths)).unwrap(), newer);

    // A newer session file this build cannot read is the newer build's, not damaged.
    std::fs::write(paths.session_file(), br#"{"kind":"from_the_future"}"#).unwrap();
    let outcome = restore_with(&paths, &options, &keyring).await;
    assert!(matches!(
        outcome,
        RestoreOutcome::Blocked(Blocked {
            hold: Hold::Newer,
            ..
        })
    ));

    // A logout takes the mark with what it described; nothing left, no mark matters.
    clear_with(&paths, None, &keyring).await;
    assert!(!format_file(&paths).exists());
    std::fs::write(format_file(&paths), newer).unwrap();
    assert!(matches!(
        restore_with(&paths, &options, &keyring).await,
        RestoreOutcome::NoSession
    ));
    // A login then writes this build's over it, so the next start opens.
    let active = commit_fresh_session(&paths, logged_in("DEV2").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    assert_eq!(std::fs::read_to_string(format_file(&paths)).unwrap(), ours);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A cache that would not open (C8-7) is set aside, never deleted, and the session
/// runs on with a notice; when the store does not open without it either, it goes
/// back as it was. What each try opened is closed before the caches move: the
/// journal of a cache that opened is written into it and deleted, not moved along
/// to be deleted later by its name, which the new cache has then.
#[tokio::test]
async fn a_damaged_cache_is_set_aside_and_the_session_still_restores() {
    let paths = temp_paths("damaged-cache");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    // Closed before the damage: a store that closes after it writes its journal into
    // the damaged file, and with that makes it whole again.
    end(&paths, active).await;
    let store = paths.store_dir();
    let (events, media) = (store.join(CACHE_DBS[0]), store.join(CACHE_DBS[1]));
    // The SDK's own names: a store it made has both.
    assert!(events.is_file() && media.is_file());
    let damage = |file: &Path, words: &[u8]| {
        for journal in ["-wal", "-shm", "-journal"] {
            let mut name = file.as_os_str().to_owned();
            name.push(journal);
            let _ = std::fs::remove_file(&name);
        }
        std::fs::write(file, words.repeat(200)).unwrap();
    };
    damage(&events, b"not a database, only damage ");
    let outcome = restore_with(&paths, &options, &keyring).await;
    let RestoreOutcome::Running { session, notice } = outcome else {
        panic!("a damaged cache stopped the restore");
    };
    end(&paths, session).await;
    assert_eq!(notice.as_deref(), Some(CACHES_SET_ASIDE));
    let first = damaged_cache_dir(&paths, 1);
    assert_eq!(
        std::fs::read(first.join(CACHE_DBS[0])).unwrap(),
        b"not a database, only damage ".repeat(200)
    );
    // The two databases, without a journal of the media cache, which the first try
    // opened.
    let mut moved: Vec<String> = std::fs::read_dir(&first)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    moved.sort();
    assert_eq!(moved, CACHE_DBS);
    // New ones in their place.
    assert!(events.is_file() && media.is_file());

    // A store that does not open without its caches either: they go back.
    damage(&events, b"damaged again ");
    damage(
        &store.join("matrix-sdk-state.sqlite3"),
        b"the state is damaged ",
    );
    let media_bytes = std::fs::read(&media).unwrap();
    let outcome = restore_with(&paths, &options, &keyring).await;
    assert!(matches!(
        outcome,
        RestoreOutcome::Blocked(Blocked {
            hold: Hold::Unreadable,
            ..
        })
    ));
    // Nothing the two tries opened is open any more (where that can be told).
    assert_ne!(store_open(&paths).await, Some(true));
    assert_eq!(
        std::fs::read(&events).unwrap(),
        b"damaged again ".repeat(200)
    );
    assert_eq!(std::fs::read(&media).unwrap(), media_bytes);
    assert!(!damaged_cache_dir(&paths, 2).exists());
    assert!(first.join(CACHE_DBS[0]).is_file());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// Whether a file in the store folder of `paths` is open in this process.
async fn store_open(paths: &Paths) -> Option<bool> {
    let store = paths.store_dir();
    on_disk(move |disk| open_in(disk, &store)).await
}

/// The end of a session closes its stores also where the client lives on (the SDK's
/// own tasks hold it a while): when it returns nothing in the store folder is open,
/// and what still holds the client can no longer use them, so nothing is written
/// into a store set aside, or made again in a folder being deleted.
#[tokio::test]
async fn the_end_of_a_session_closes_its_stores_while_a_task_still_holds_the_client() {
    let paths = temp_paths("close-held");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let held = active.client.clone();
    let Some(open) = store_open(&paths).await else {
        return no_proc();
    };
    assert!(open);
    close(&paths, active).await;
    assert!(closed_while_held(&paths, &held).await);
    drop(held);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A session that ends for good (a logout, an expired session) closes its search
/// index before the index's folder is deleted ([`close_for_good`]), also where the
/// client lives on (the SDK's own tasks hold it a while): what still holds it has
/// no room's index open any more, which would write into the room's folder, nothing
/// of the index is open, and the folder goes whole.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_for_good_closes_the_search_index_while_a_task_holds_the_client() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    const ROOM: &str = "!indexed:localhost";
    const WORD: &str = "mooncake";
    let said = serde_json::json!({
        "type": "m.room.message",
        "content": { "msgtype": "m.text", "body": format!("a {WORD} for everyone") },
        "sender": "@bob:localhost",
        "event_id": "$said",
        "origin_server_ts": 1_700_000_000_000_u64,
    });
    let mut room = fake::joined(false, vec![]);
    room["timeline"] = serde_json::json!({ "events": [said], "limited": false });
    let server = fake::Server::start(serde_json::json!({ "join": { ROOM: room } })).await;
    let paths = temp_paths("index-closed");
    let client = offline_client(&paths, &server.url, "a passphrase", false)
        .await
        .unwrap();
    let session = AuthSession::Matrix(MatrixSession {
        meta: matrix_sdk::SessionMeta {
            user_id: fake::ME.try_into().unwrap(),
            device_id: "FAKE".into(),
        },
        tokens: SessionTokens {
            access_token: "token".into(),
            refresh_token: None,
        },
    });
    client.restore_session(session).await.unwrap();
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    // How many messages a search of the room's index finds.
    async fn found(client: &Client) -> usize {
        let room = client.get_room(ROOM.try_into().unwrap()).expect("the room");
        room.search(WORD, 10, None)
            .await
            .map_or(0, |result| result.total_count)
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while found(&client).await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the index never found it");
    assert!(paths.search_dir().join(ROOM).is_dir());

    let held = client.clone();
    let active = ActiveSession {
        client,
        passphrase: "a passphrase".to_owned(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
        target: logged_in_target("FAKE"),
    };
    close_for_good(&paths, active).await;
    assert_eq!(found(&held).await, 0, "the room's index is still open");
    assert!(!paths.search_dir().join(ROOM).exists());
    let search = paths.search_dir();
    match on_disk(move |disk| open_in(disk, &search)).await {
        Some(open) => assert!(!open, "a file of the index stayed open"),
        None => no_proc(),
    }
    clear_with(&paths, None, &TestKeyring::default()).await;
    assert!(!paths.search_dir().exists());
    drop(held);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store that does not open lets the others open to their end before the open
/// fails ([`offline_client`]): none is dropped half way, with a database it had
/// begun to open opened a moment later by nothing that is waited for. Each cache
/// then has the tables of the same cache opened alone.
#[tokio::test]
async fn a_store_that_does_not_open_leaves_none_of_the_others_half_opened() {
    let alone = temp_paths("opened-alone");
    let config = sqlite_store_config(&alone, "a passphrase");
    drop(
        matrix_sdk::SqliteEventCacheStore::open_with_config(&config)
            .await
            .unwrap(),
    );
    drop(
        matrix_sdk::SqliteMediaStore::open_with_config(&config)
            .await
            .unwrap(),
    );
    assert!(until_closed(&alone.store_dir()).await);
    // The schema cookie, which every change to a database's tables counts up. (Not
    // of the keys' database: opened whole, it is one higher in some opens than in
    // others.)
    let tables = |paths: &Paths, name: &str| -> Vec<u8> {
        let bytes = std::fs::read(paths.store_dir().join(name)).unwrap_or_default();
        bytes.get(40..44).unwrap_or_default().to_vec()
    };
    let paths = temp_paths("opened-half");
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(
        paths.store_dir().join("matrix-sdk-state.sqlite3"),
        b"the state is damaged ".repeat(200),
    )
    .unwrap();
    assert!(
        offline_client(&paths, OFFLINE, "a passphrase", false)
            .await
            .is_err()
    );
    assert!(until_closed(&paths.store_dir()).await);
    for name in CACHE_DBS {
        assert_ne!(tables(&alone, name), [0; 4], "{name}");
        assert_eq!(tables(&paths, name), tables(&alone, name), "{name}");
    }
    for paths in [alone, paths] {
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

/// The stores that opened beside one that did not are closed before the open fails
/// ([`close_opened`]): each writes its journal into its database then, on every
/// system, not only once its last connection goes on the blocking threads. The SDK
/// logs a line for each store it closes.
#[tokio::test]
async fn a_store_that_does_not_open_has_the_others_closed_before_the_open_fails() {
    let log = crate::logging::ThreadLog::start("off,matrix_sdk_sqlite=info");
    let paths = temp_paths("closed-beside");
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(
        paths.store_dir().join("matrix-sdk-state.sqlite3"),
        b"the state is damaged ".repeat(200),
    )
    .unwrap();
    assert!(
        offline_client(&paths, OFFLINE, "a passphrase", false)
            .await
            .is_err()
    );
    let log = log.text();
    for store in ["Event cache store", "Media store", "Crypto store"] {
        let line = format!("{store} pause: pool closed");
        assert_eq!(log.matches(&line).count(), 1, "{store}: {log}");
    }
    assert_eq!(log.matches("pause: pool closed").count(), 3, "{log}");
    assert!(until_closed(&paths.store_dir()).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A login sets no store aside that this process still has open: what holds it open
/// would delete the journal of the new store made in its place when it closes
/// (`open_in`). Nothing changes; once the store is closed the login goes on.
#[tokio::test]
async fn a_login_sets_no_store_aside_that_is_still_open() {
    let paths = temp_paths("aside-still-open");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let held = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    if store_open(&paths).await.is_none() {
        return no_proc();
    }
    let session = std::fs::read(paths.session_file()).unwrap();
    let err = commit_fresh_session(&paths, logged_in("DEV2").await, &options, &keyring)
        .await
        .err()
        .expect("the login stops");
    assert_eq!(format!("{err:#}"), STORE_STILL_OPEN);
    assert!(set_aside_paths(&DISK, &paths).is_empty());
    assert_eq!(std::fs::read(paths.session_file()).unwrap(), session);
    end(&paths, held).await;
    let next = commit_fresh_session(&paths, logged_in("DEV2").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, next).await;
    assert_eq!(set_aside_paths(&DISK, &paths).len(), 1);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A restore sets no cache aside while a file in the store is open in this process,
/// other than what its own first try opened (which it waits for): what holds it may
/// still delete files there by their names. The start waits ("Try again"), with the
/// caches where they were; once the file is closed, the same start sets the damaged
/// caches aside and runs on.
#[tokio::test]
async fn a_restore_sets_no_cache_aside_while_the_store_is_still_open() {
    let paths = temp_paths("caches-still-open");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    // Both caches damaged: neither opens in the first try, so no journal of a cache
    // is left to go by its name while they move (what would without the wait).
    let caches = CACHE_DBS.map(|name| paths.store_dir().join(name));
    let damage = b"not a database, only damage ".repeat(200);
    for cache in &caches {
        for journal in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{journal}", cache.display()));
        }
        std::fs::write(cache, &damage).unwrap();
    }
    // Open as by a client of the session before that was not closed. (Not one of
    // the databases: a database file written over while a client has it open shares
    // that client's journal by its name.)
    let held = std::fs::File::create(paths.store_dir().join("held")).unwrap();
    if store_open(&paths).await.is_none() {
        return no_proc();
    }
    let RestoreOutcome::Blocked(Blocked { hold, reason }) =
        restore_with(&paths, &options, &keyring).await
    else {
        panic!("a cache was set aside while the store was open");
    };
    assert_eq!(hold, Hold::Unreadable);
    assert_eq!(reason, STORE_IN_USE);
    assert!(!damaged_cache_dir(&paths, 1).exists());
    for cache in &caches {
        assert_eq!(std::fs::read(cache).unwrap(), damage);
    }
    drop(held);
    let RestoreOutcome::Running { session, .. } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("the closed store does not restore without its damaged cache");
    };
    end(&paths, session).await;
    for name in CACHE_DBS {
        assert_eq!(
            std::fs::read(damaged_cache_dir(&paths, 1).join(name)).unwrap(),
            damage
        );
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// Whether the stores of `held`, a client that somebody still holds, are closed for
/// good: it can no longer use them, and none of their files stays open. (One may be
/// open for a moment even now: a connection that one of the SDK's own tasks was just
/// opening, see [`until_closed`].)
async fn closed_while_held(paths: &Paths, held: &Client) -> bool {
    let token = matrix_sdk_base::StateStoreDataKey::SyncToken;
    let refused = held.state_store().get_kv_data(token).await.is_err();
    refused && until_closed(&paths.store_dir()).await
}

/// The client that a step which stopped had opened, held as the SDK's own tasks may.
fn still_held(held: &std::sync::Mutex<Option<Client>>) -> Client {
    let client = crate::locks::lock_or_recover(held).take();
    client.expect("the stores were opened")
}

/// Said by a test that tells which files are open by `/proc`, where there is none.
fn no_proc() {
    eprintln!("skipped: without /proc what is open cannot be told");
}

/// A login whose session cannot be saved (a folder where its file goes) stops with
/// its stores closed ([`let_go`]): the SDK's own tasks still hold the client then
/// (its encryption setup asks the server), and the logout the login screen offers
/// deletes the stores at once.
#[tokio::test]
async fn a_login_that_cannot_save_its_session_leaves_its_stores_closed() {
    let paths = temp_paths("unsaved-login");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    std::fs::create_dir_all(paths.session_file().join("in-the-way")).unwrap();
    let (slot, held) = super::super::ActiveClientSlot::holding();
    let login = Login::of(&logged_in("DEV1").await).unwrap();
    let saving = Saving::default();
    let err = commit_fresh_session_tracked(&paths, login, &options, &keyring, Some(&slot), &saving)
        .await
        .err()
        .expect("the login stops");
    // At the last step, with the stores open.
    assert!(format!("{err:#}").starts_with("could not write"), "{err:#}");
    assert!(paths.store_dir().is_dir());
    let held = still_held(&held);
    assert!(closed_while_held(&paths, &held).await);
    std::fs::remove_dir_all(paths.session_file()).unwrap();
    clear_with(&paths, Some(&logged_in_target("DEV1")), &keyring).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The same for a login again that keeps its store: its session file cannot be
/// written (the folder takes no new file), and the login again stops with the
/// store closed.
#[tokio::test]
async fn a_login_again_that_cannot_save_its_session_leaves_its_stores_closed() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: as root every folder takes new files");
        return;
    }
    let paths = temp_paths("unsaved-login-again");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let passphrase = first.passphrase.clone();
    end(&paths, first).await;
    // Everything but the session file can be written.
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    let mode = |mode: u32| {
        std::fs::set_permissions(&paths.data_dir, std::fs::Permissions::from_mode(mode))
    };
    mode(0o500).unwrap();
    let (slot, held) = super::super::ActiveClientSlot::holding();
    let again = commit_preserved_reauth(
        &paths,
        Login::of(&logged_in("DEV1").await).unwrap(),
        &passphrase,
        false,
        None,
        &options,
        &keyring,
        Some(&slot),
        &Saving::default(),
    )
    .await;
    mode(0o700).unwrap();
    let err = again.err().expect("the login again stops");
    assert!(format!("{err:#}").starts_with("could not write"), "{err:#}");
    let held = still_held(&held);
    assert!(closed_while_held(&paths, &held).await);
    clear_with(&paths, Some(&logged_in_target("DEV1")), &keyring).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A start whose session does not restore over its store (the session file names
/// another device than the store's keys) waits with the store closed.
#[tokio::test]
async fn a_start_whose_session_does_not_restore_leaves_its_stores_closed() {
    let paths = temp_paths("unrestored");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, first).await;
    let saved = std::fs::read_to_string(paths.session_file()).unwrap();
    assert!(saved.contains("\"DEV1\""));
    std::fs::write(paths.session_file(), saved.replace("\"DEV1\"", "\"DEV9\"")).unwrap();
    let (slot, held) = super::super::ActiveClientSlot::holding();
    let RestoreOutcome::Blocked(Blocked { hold, reason }) =
        restore_with_slot(&paths, &options, &keyring, Some(&slot)).await
    else {
        panic!("a session of another device restores over the store");
    };
    assert_eq!(hold, Hold::Unreadable);
    assert!(reason.starts_with("Could not restore your session"));
    let held = still_held(&held);
    assert!(closed_while_held(&paths, &held).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A journal that its connection deleted as it closed, after the caches were listed,
/// is no reason to keep them in place; a database that is gone still is.
#[test]
fn a_journal_gone_by_its_turn_does_not_keep_the_caches_in_place() {
    let paths = temp_paths("journal-gone");
    let store = paths.store_dir();
    std::fs::create_dir_all(&store).unwrap();
    for db in CACHE_DBS {
        std::fs::write(store.join(db), db).unwrap();
    }
    let listed =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| name.to_string()).collect() };
    let media_journal = format!("{}-wal", CACHE_DBS[1]);
    let aside = move_named_aside(
        &DISK,
        &paths,
        listed(&[&media_journal, CACHE_DBS[0], CACHE_DBS[1]]),
    )
    .expect("the caches were kept in place");
    assert_eq!(aside.moved, listed(&CACHE_DBS));
    for db in CACHE_DBS {
        assert_eq!(std::fs::read(aside.dir.join(db)).unwrap(), db.as_bytes());
        assert!(!store.join(db).exists());
    }

    // Moved back, then a database is listed that is gone: the other stays in place.
    put_caches_back(&DISK, &paths, aside, false);
    std::fs::remove_file(store.join(CACHE_DBS[1])).unwrap();
    assert!(move_named_aside(&DISK, &paths, listed(&CACHE_DBS)).is_none());
    assert_eq!(
        std::fs::read(store.join(CACHE_DBS[0])).unwrap(),
        CACHE_DBS[0].as_bytes()
    );
    assert!(!damaged_cache_dir(&paths, 1).exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[test]
fn only_the_caches_files_are_taken_for_cache_files() {
    for name in [
        "matrix-sdk-event-cache.sqlite3",
        "matrix-sdk-event-cache.sqlite3-wal",
        "matrix-sdk-media.sqlite3-shm",
    ] {
        assert!(is_cache_file(name), "{name}");
    }
    for name in [
        CRYPTO_DB,
        "matrix-sdk-state.sqlite3",
        "matrix-sdk-event-cache.sqlite3.bak",
        "damaged-cache.1",
    ] {
        assert!(!is_cache_file(name), "{name}");
    }
}

#[tokio::test]
async fn nothing_is_deleted_to_make_room_once_every_set_aside_name_is_taken() {
    let paths = temp_paths("aside-full");
    for n in 1..=crate::storage::ASIDE_MOST {
        std::fs::create_dir_all(aside_dir(&paths, n)).unwrap();
    }
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"keep").unwrap();
    std::fs::write(paths.session_file(), b"{}").unwrap();
    let err = aside_for(&DISK, &paths).unwrap_err();
    assert!(format!("{err:#}").contains("Move some of them elsewhere"));
    assert_eq!(
        std::fs::read(paths.store_dir().join("db")).unwrap(),
        b"keep"
    );
    assert!(paths.session_file().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn an_ended_session_keeps_its_passphrase_and_keyring_entry_and_asks_for_a_login() {
    let paths = temp_paths("ended");
    let keyring = TestKeyring::default();
    let active = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    let target = active.target.clone();
    let passphrase = active.passphrase.clone();
    end(&paths, active).await;
    keyring
        .entries
        .lock()
        .unwrap()
        .insert(target.keyring_key(&paths.profile), "in-keyring".into());

    forget_with(&paths, Some(&target), &keyring).await;
    let text = String::from_utf8(std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert!(!text.contains("tok_secret"), "the tokens go");
    let saved = read_saved(&DISK, &paths).unwrap();
    assert!(matches!(saved.auth, SavedAuth::Ended { .. }));
    assert_eq!(saved.passphrase.as_deref(), Some(passphrase.as_str()));
    assert!(keyring.entries.lock().unwrap().len() == 1);
    assert!(matches!(
        restore_with(
            &paths,
            &WorkerOptions::agent(SecretStoreMode::File),
            &keyring
        )
        .await,
        RestoreOutcome::NoSession
    ));
    // The next login sets the store aside with it: it still opens.
    let next = commit_fresh_session(
        &paths,
        logged_in("DEV2").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, next).await;
    let asides = set_aside_paths(&DISK, &paths);
    assert_eq!(asides.len(), 1);
    identity_in(&asides[0], &keyring, "DEV1").await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn sqlite_store_config_caps_pool_and_opens_offline_client() {
    let paths = temp_paths("sqlite-pool-cap");
    paths.create_dirs().unwrap();
    let cfg = sqlite_store_config(&paths, "unit-test-secret");
    let debug = format!("{cfg:?}");
    assert!(
        debug.contains(&format!("max_size: {SQLITE_POOL_MAX_SIZE}")),
        "{debug}"
    );
    assert!(!debug.contains("unit-test-secret"));
    let client = offline_client(&paths, "http://127.0.0.1:1", "unit-test-secret", false)
        .await
        .unwrap();
    // One process per profile (the profile lock): no lease renewed in SQLite every 50 ms.
    assert!(matches!(
        client.cross_process_lock_config(),
        matrix_sdk_base::cross_process_lock::CrossProcessLockConfig::SingleProcess
    ));
    // `serve`'s client: no back-pagination queue, so no backfill of any room.
    let cache = crate::matrix::cache::of(&client).expect("an event cache");
    assert!(cache.back_pagination_queue().is_none());
    assert!(close_stores(client, &paths.store_dir()).await);
    // The app's: with the queue, which the search history needs.
    let client = offline_client(&paths, "http://127.0.0.1:1", "unit-test-secret", true)
        .await
        .unwrap();
    let cache = crate::matrix::cache::of(&client).expect("an event cache");
    assert!(cache.back_pagination_queue().is_some());
    assert!(close_stores(client, &paths.store_dir()).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A client on the stores of `paths` as matrix-rat 1.8 and main before
/// [`CryptoHandle`] built it: the crypto store handed over as it was opened, with
/// nothing kept of it.
async fn offline_client_of_before(paths: &Paths, passphrase: &str) -> Client {
    let config = sqlite_store_config(paths, passphrase);
    let stores = matrix_sdk::config::StoreConfig::new(
        matrix_sdk_base::cross_process_lock::CrossProcessLockConfig::SingleProcess,
    )
    .state_store(
        matrix_sdk::SqliteStateStore::open_with_config(&config)
            .await
            .unwrap(),
    )
    .event_cache_store(
        matrix_sdk::SqliteEventCacheStore::open_with_config(&config)
            .await
            .unwrap(),
    )
    .media_store(
        matrix_sdk::SqliteMediaStore::open_with_config(&config)
            .await
            .unwrap(),
    )
    .crypto_store(
        matrix_sdk::SqliteCryptoStore::open_with_config(&config)
            .await
            .unwrap(),
    );
    Client::builder()
        .homeserver_url(OFFLINE)
        .store_config(stores)
        .cross_process_store_config(
            matrix_sdk_base::cross_process_lock::CrossProcessLockConfig::SingleProcess,
        )
        .with_encryption_settings(encryption_settings())
        .build()
        .await
        .unwrap()
}

/// The identity key a client has on its stores once the session is restored.
async fn identity_key(client: &Client) -> String {
    client
        .restore_session(AuthSession::Matrix(password_session_of(
            "@alice:localhost",
            "DEV1",
            "tok_secret",
        )))
        .await
        .unwrap();
    client.encryption().ed25519_key().await.unwrap()
}

/// The crypto store is shared with a weak hold now ([`CryptoHandle`]): the same
/// files, opened the same way, in both directions. And the key of the device that
/// catches messages while logged out lies in the SDK's own slot, where the SDK
/// finds it.
#[tokio::test]
async fn a_profile_opens_the_same_with_the_crypto_store_shared_and_as_it_was_before() {
    use matrix_sdk_base::crypto::store::types::{Changes, DehydratedDeviceKey};
    let paths = temp_paths("crypto-store-shared");
    let secret = "unit-test-secret";
    let before = offline_client_of_before(&paths, secret).await;
    let identity = identity_key(&before).await;
    assert!(close_stores(before, &paths.store_dir()).await);

    let (client, crypto) = offline_client_tracked(&paths, OFFLINE, secret, false, None)
        .await
        .unwrap();
    assert_eq!(identity_key(&client).await, identity);
    let key = DehydratedDeviceKey::new();
    {
        let store = crypto.open(&client).expect("the crypto store is open");
        store
            .save_changes(Changes {
                dehydrated_device_pickle_key: Some(key.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    assert!(close_stores(client, &paths.store_dir()).await);
    // The SDK's own tasks may hold the client a moment longer, its files closed.
    tokio::time::timeout(Duration::from_secs(10), async {
        while crypto.is_open() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the store goes with the client");

    let before = offline_client_of_before(&paths, secret).await;
    assert_eq!(identity_key(&before).await, identity);
    assert!(close_stores(before, &paths.store_dir()).await);

    let (client, crypto) = offline_client_tracked(&paths, OFFLINE, secret, false, None)
        .await
        .unwrap();
    let kept = crypto
        .open(&client)
        .expect("the crypto store is open")
        .load_dehydrated_device_pickle_key()
        .await
        .unwrap()
        .expect("the key is still there");
    assert!(kept.to_base64() == key.to_base64());
    assert!(close_stores(client, &paths.store_dir()).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The weak way to the crypto store is still there when a session ends, and was
/// used in it: the store's files close all the same, at a logout as when a login
/// fails half way or a client is replaced ([`close_stores`] is the end of them all).
#[tokio::test]
async fn the_shared_crypto_store_is_closed_with_the_client_though_the_way_to_it_is_kept() {
    let paths = temp_paths("crypto-store-closed");
    let slot = super::super::ActiveClientSlot::default();
    let (client, crypto) =
        offline_client_tracked(&paths, OFFLINE, "unit-test-secret", false, Some(&slot))
            .await
            .unwrap();
    let also = crypto.clone();
    assert!(
        crypto
            .open(&client)
            .unwrap()
            .load_dehydrated_device_pickle_key()
            .await
            .unwrap()
            .is_none()
    );
    if store_open(&paths).await.is_none() {
        return no_proc();
    }
    assert!(close_stores(client, &paths.store_dir()).await);
    assert!(!slot.is_alive());
    assert!(!crypto.is_open() && !also.is_open());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// Not a test of ours: where matrix-sdk (0.21.0) keeps a value an app gives it. Opened
/// as we open them, the crypto store encrypts it, and the state store writes it into
/// its database as it is (only its name is hashed). So nothing secret may go into the
/// state store's custom values here; the browser's state store does encrypt them.
#[tokio::test]
async fn the_state_store_keeps_custom_values_in_the_clear_and_the_crypto_store_does_not() {
    use matrix_sdk_base::StateStore;
    use matrix_sdk_base::crypto::store::CryptoStore;
    let paths = temp_paths("custom-values");
    paths.create_dirs().unwrap();
    let config = sqlite_store_config(&paths, "unit-test-secret");
    let state = matrix_sdk::SqliteStateStore::open_with_config(&config)
        .await
        .unwrap();
    let crypto = matrix_sdk::SqliteCryptoStore::open_with_config(&config)
        .await
        .unwrap();
    let (in_state, in_crypto) = (b"value-in-the-state-store", b"value-in-the-crypto-store");
    StateStore::set_custom_value(&state, b"a-name", in_state.to_vec())
        .await
        .unwrap();
    CryptoStore::set_custom_value(&crypto, "a-name", in_crypto.to_vec())
        .await
        .unwrap();
    StateStore::close(&state).await.unwrap();
    CryptoStore::close(&crypto).await.unwrap();
    drop((state, crypto));
    // SQLite puts its journal into the database and deletes it with the last
    // connection, which closes on a thread of its own.
    assert!(until_closed(&paths.store_dir()).await);
    let on_disk: Vec<u8> = std::fs::read_dir(paths.store_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .flat_map(|path| std::fs::read(path).unwrap())
        .collect();
    let holds = |value: &[u8]| on_disk.windows(value.len()).any(|part| part == value);
    assert!(holds(in_state), "the state store encrypts them now");
    assert!(!holds(in_crypto));
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn a_session_file_left_half_written_goes_with_the_next_write_and_at_a_logout() {
    let paths = temp_paths("half-a-session");
    paths.create_dirs().unwrap();
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let halves = ["session.json.4242-7.new", "session.json.tmp"];
    // Not the app's own.
    let mine = paths.data_dir.join("session.json.mine");
    std::fs::write(&mine, b"mine").unwrap();
    let leave = || {
        for half in halves {
            std::fs::write(paths.data_dir.join(half), b"half").unwrap();
        }
    };
    let left = || {
        let mut halves = halves.iter().map(|half| paths.data_dir.join(half));
        halves.any(|half| half.exists())
    };

    leave();
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    assert!(!left(), "a login leaves them");

    leave();
    save_tokens(&paths, &active.client, &active.passphrase, false, None, ())
        .await
        .unwrap();
    assert!(!left(), "saving renewed tokens leaves them");

    leave();
    end(&paths, active).await;
    clear_with(&paths, None, &keyring).await;
    assert!(!left(), "a logout leaves them");
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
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

#[tokio::test]
async fn a_logout_deletes_the_store_once_more_when_it_is_not_gone_at_first() {
    let paths = temp_paths("logout-store-again");
    let Some(closes) = held_a_moment(&paths.store_dir()) else {
        return;
    };
    let keyring = TestKeyring::default();
    tokio::join!(clear_with(&paths, None, &keyring), closes);
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn logout_removes_pending_drafts_and_half_written_temp_files() {
    let paths = temp_paths("logout-clears-pending-drafts");
    paths.create_dirs().unwrap();
    let drafts = paths.pending_drafts_file();
    let damaged = paths.data_dir.join("pending-drafts.json.damaged");
    let half = paths.data_dir.join("pending-drafts.json.4242-0.new");
    // Drafts that the file had no room for, and those of another account: plain text as well.
    let beside = [".left-out", ".kept", ".kept.1", ".other-account"]
        .map(|end| paths.data_dir.join(format!("pending-drafts.json{end}")));
    for file in &beside {
        std::fs::write(file, b"texts").unwrap();
    }
    std::fs::write(&drafts, b"{}").unwrap();
    std::fs::write(&damaged, b"bad").unwrap();
    std::fs::write(&half, b"partial").unwrap();

    let keyring = TestKeyring::default();
    clear_with(&paths, None, &keyring).await;

    assert!(!drafts.exists(), "logout must remove pending-drafts.json");
    assert!(!damaged.exists(), "logout must remove set-aside drafts");
    assert!(
        !beside.iter().any(|file| file.exists()),
        "logout must remove every file with drafts beside it"
    );
    assert!(
        !half.exists(),
        "logout must remove half-written temp drafts"
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
