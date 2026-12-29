use std::time::Duration;

use matrix_sdk::{AuthSession, Client};

use super::super::caches::CACHE_DBS;
use super::super::closing::close_stores;
use super::super::new_login::commit_fresh_session;
use super::{
    CRYPTO_DB, SQLITE_POOL_MAX_SIZE, encryption_settings, offline_client, offline_client_tracked,
    sqlite_store_config, store_has_keys,
};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{Blocked, Hold, RestoreOutcome};
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::session::tests::{
    DISK, OFFLINE, TestKeyring, end, logged_in, no_proc, password_session_of, store_open,
    temp_paths,
};
use crate::matrix::session::{restore_with, until_closed};
use crate::paths::Paths;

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
/// ([`super::close_opened`]): each writes its journal into its database then, on every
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
/// [`crate::matrix::crypto_handle::CryptoHandle`] built it: the crypto store handed over as it
/// was opened, with nothing kept of it.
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

/// The crypto store is shared with a weak hold now
/// ([`crate::matrix::crypto_handle::CryptoHandle`]): the same files, opened the same way, in
/// both directions. And the key of the device that catches messages while logged out lies in the
/// SDK's own slot, where the SDK finds it.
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
    let slot = crate::matrix::ActiveClientSlot::default();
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
