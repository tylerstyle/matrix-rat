//! The SDK's stores of a session on the disk (keys, rooms, events, media): opening them with
//! their passphrase, and what to do when one does not open.
//!
//! Closing them is in `closing.rs`, caches that are damaged in `caches.rs`, and the stores of
//! earlier logins in `set_aside.rs`.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::{Client, reqwest};

use super::caches::{move_caches_aside, put_caches_back};
#[cfg(test)]
use super::closing::close_stores;
use super::closing::{CLOSE_MOST, until_closed};
use super::homeserver::{http_client, https_only};
use super::{OnDisk, on_disk};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::paths::Paths;

/// Encryption choices shared by every client. Message keys missing for a message are
/// fetched from the server-side backup when this device can use it (after recovery or
/// verification). Cross-signing is never set up behind the user's back: creating an
/// account's identity is an explicit action.
pub(super) fn encryption_settings() -> EncryptionSettings {
    EncryptionSettings {
        auto_enable_cross_signing: false,
        backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        auto_enable_backups: false,
    }
}

/// Maximum SQLite connections per store (`state`, `event_cache`, `media`, `crypto`).
/// `matrix-sdk-sqlite` defaults to `num_cpus::get_physical() * 4` (56 per store = 224
/// across all four stores on a 14-core CPU), and `deadpool` keeps opened connections alive
/// for the whole run (each holding 2–3 FDs and up to 2 MiB of SQLite page cache). SQLite
/// WAL allows one writer plus concurrent readers; 4 connections per store (16 total) is
/// double the SDK's minimum of 2 and keeps open FDs, caches, and blocking-pool bursts low.
const SQLITE_POOL_MAX_SIZE: usize = 4;

#[cfg(test)]
pub(crate) fn sqlite_store_config(
    paths: &Paths,
    passphrase: &str,
) -> matrix_sdk::SqliteStoreConfig {
    store_config_in(&paths.store_dir(), passphrase)
}

pub(super) fn store_config_in(dir: &Path, passphrase: &str) -> matrix_sdk::SqliteStoreConfig {
    matrix_sdk::SqliteStoreConfig::new(dir)
        .passphrase(Some(passphrase))
        .pool_max_size(SQLITE_POOL_MAX_SIZE)
}

/// Said when the stores of a session do not open.
const STORES_NOT_OPENED: &str = "could not open the local stores";

/// [`offline_client_tracked`], for a client that no slot has to know.
#[cfg(test)]
pub(in crate::matrix) async fn offline_client(
    paths: &Paths,
    homeserver: &str,
    passphrase: &str,
    back_pagination: bool,
) -> Result<Client> {
    offline_client_tracked(paths, homeserver, passphrase, back_pagination, None)
        .await
        .map(|(client, _)| client)
}

/// Opens the profile's stores ([`open_client`]), with its search index.
///
/// For a saved session: uses the known URL and makes no network request, so the app
/// starts from its local stores even when offline.
///
/// `back_pagination`: with the SDK's back-pagination queue (see
/// [`crate::matrix::WorkerOptions::back_pagination`]), which cannot be added later.
pub(in crate::matrix) async fn offline_client_tracked(
    paths: &Paths,
    homeserver: &str,
    passphrase: &str,
    back_pagination: bool,
    slot: Option<&crate::matrix::ActiveClientSlot>,
) -> Result<(Client, CryptoHandle)> {
    open_client(Opening {
        dir: paths.store_dir(),
        search_dir: Some(paths.search_dir()),
        homeserver,
        passphrase,
        back_pagination,
        http: None,
        requests: crate::matrix::requests::config(),
        slot,
    })
    .await
}

/// Stores on disk, and the client that is to use them.
pub(super) struct Opening<'a> {
    /// The folder of the four stores.
    pub(super) dir: PathBuf,
    /// The folder of the search index. Without one the client keeps an empty one in
    /// memory.
    pub(super) search_dir: Option<PathBuf>,
    pub(super) homeserver: &'a str,
    pub(super) passphrase: &'a str,
    /// See [`crate::matrix::WorkerOptions::back_pagination`].
    pub(super) back_pagination: bool,
    /// What sends its requests, where the address alone does not say it ([`https_only`]).
    pub(super) http: Option<reqwest::Client>,
    /// How often its requests are tried.
    pub(super) requests: matrix_sdk::config::RequestConfig,
    pub(super) slot: Option<&'a crate::matrix::ActiveClientSlot>,
}

/// Opens the SQLite/crypto-store `Client` of a folder and immediately registers it in
/// `slot` (when provided) right after `Client::builder().build()` so the respawn/quit
/// drop fence observes the SQLite `Client` even if session restore or token save fails
/// or panics before returning `ActiveSession`. (In-memory clients built during login via
/// `discover_memory_client` hold no SQLite/crypto store files on disk.)
///
/// The four stores open side by side, as the SDK's builder opens them, but each to its
/// end: the builder stops at the first that fails and drops the others half way, and
/// a database one of them had begun to open on the blocking threads is then opened
/// after all, a moment later and by nothing that is waited for. Whatever follows a
/// failed open (the caches set aside, [`open_store`]) waits for the store's files to
/// be closed ([`super::closing::open_in`]), which only sees a database once it is open. Those that
/// opened are closed before a failed open returns ([`close_opened`]).
///
/// The crypto store goes to the client whole, as the builder would make it; what comes
/// back with the client is a weak way to it ([`CryptoHandle`]), which holds nothing open.
///
/// A session saved with an https address sends nothing over plain http, wherever an answer
/// of the server leads; one saved with `http://` goes on as it is.
pub(super) async fn open_client(opening: Opening<'_>) -> Result<(Client, CryptoHandle)> {
    let http = match opening.http {
        Some(http) => Some(http),
        None if https_only(opening.homeserver) => {
            Some(http_client(true).build().context(STORES_NOT_OPENED)?)
        }
        None => None,
    };
    let config = store_config_in(&opening.dir, opening.passphrase);
    let (state, events, media, crypto) = futures::join!(
        matrix_sdk::SqliteStateStore::open_with_config(&config),
        matrix_sdk::SqliteEventCacheStore::open_with_config(&config),
        matrix_sdk::SqliteMediaStore::open_with_config(&config),
        matrix_sdk::SqliteCryptoStore::open_with_config(&config),
    );
    let (stores, handle) = match (state, events, media, crypto) {
        (Ok(state), Ok(events), Ok(media), Ok(crypto)) => {
            let (crypto, handle) = CryptoHandle::share(crypto);
            let stores = matrix_sdk::config::StoreConfig::new(
                matrix_sdk_base::cross_process_lock::CrossProcessLockConfig::SingleProcess,
            )
            .state_store(state)
            .event_cache_store(events)
            .media_store(media)
            .crypto_store(crypto);
            (stores, handle)
        }
        (state, events, media, crypto) => {
            close_opened(&state, &events, &media, &crypto).await;
            let failed = [state.err(), events.err(), media.err(), crypto.err()];
            return match failed.into_iter().flatten().next() {
                Some(err) => Err(err).context(STORES_NOT_OPENED),
                None => Err(anyhow!(STORES_NOT_OPENED)),
            };
        }
    };
    // Only one process ever opens a profile's stores: the app and `serve` take the profile
    // lock (`lock.rs`) before any store is opened, and the agent clients open none. The
    // SDK's default lock between processes would renew a lease in SQLite every 50 ms for as
    // long as the encryption sync holds it, so even at rest it writes 20 times a second and
    // keeps blocking threads awake.
    let mut builder = Client::builder()
        .homeserver_url(opening.homeserver)
        .request_config(opening.requests)
        .with_encryption_settings(encryption_settings())
        .with_enable_automatic_back_pagination(opening.back_pagination)
        .handle_refresh_tokens();
    if let Some(dir) = opening.search_dir {
        builder = builder.search_index_store(
            matrix_sdk::search_index::SearchIndexStoreKind::EncryptedDirectory(
                dir,
                opening.passphrase.to_owned(),
            ),
        );
    }
    if let Some(http) = http {
        builder = builder.http_client(http);
    }
    let (client, crypto) = handle
        .build(builder, stores)
        .await
        .context(STORES_NOT_OPENED)?;
    if let Some(slot) = opening.slot {
        slot.set(&client);
    }
    Ok((client, crypto))
}

/// A profile of its own for the tests of what uses a session's stores: device `TESTED` of
/// the fake homeserver's account, with the stores opened as a session's are.
#[cfg(test)]
pub(in crate::matrix) async fn test_profile(
    homeserver: &str,
    tag: &str,
) -> (Paths, Client, CryptoHandle) {
    use matrix_sdk::authentication::matrix::MatrixSession;
    let root = crate::matrix::test_folder(tag);
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "test".into(),
    };
    paths.create_dirs().unwrap();
    let (client, crypto) =
        offline_client_tracked(&paths, homeserver, "unit-test-secret", false, None)
            .await
            .unwrap();
    let session = MatrixSession {
        meta: matrix_sdk::SessionMeta {
            user_id: crate::matrix::spaces::fake::ME.try_into().unwrap(),
            device_id: "TESTED".into(),
        },
        tokens: matrix_sdk::authentication::SessionTokens {
            access_token: "token".into(),
            refresh_token: None,
        },
    };
    client
        .restore_session(matrix_sdk::AuthSession::Matrix(session))
        .await
        .unwrap();
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    (paths, client, crypto)
}

/// Ends the session of [`test_profile`] as [`super::close`] does: whether no store stayed open.
#[cfg(test)]
pub(in crate::matrix) async fn test_profile_closes(client: Client, paths: &Paths) -> bool {
    close_stores(client, &paths.store_dir()).await
}

/// Closes those of the stores that opened when another did not ([`offline_client_tracked`]),
/// at most [`CLOSE_MOST`]: each writes its journal into its database and lets its
/// connection to write go, on every system. (What closes their files last still runs
/// later on the blocking threads, which [`until_closed`] waits for where it can tell.)
async fn close_opened(
    state: &std::result::Result<matrix_sdk::SqliteStateStore, impl Sized>,
    events: &std::result::Result<matrix_sdk::SqliteEventCacheStore, impl Sized>,
    media: &std::result::Result<matrix_sdk::SqliteMediaStore, impl Sized>,
    crypto: &std::result::Result<matrix_sdk::SqliteCryptoStore, impl Sized>,
) {
    let closing = async {
        // What fails to close is dropped as it is, as before.
        if let Ok(store) = state {
            let _ = matrix_sdk_base::StateStore::close(store).await;
        }
        if let Ok(store) = events {
            let _ = store.close().await;
        }
        if let Ok(store) = media {
            let _ = store.close().await;
        }
        if let Ok(store) = crypto {
            let _ = matrix_sdk_base::crypto::store::CryptoStore::close(store).await;
        }
    };
    if crate::rt::timeout(CLOSE_MOST, closing).await.is_err() {
        tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not close the stores that opened");
    }
}

pub(super) fn generate_passphrase(disk: &OnDisk) -> Result<String> {
    random_hex::<32>(disk)
}

/// `N` random bytes, as hex.
pub(super) fn random_hex<const N: usize>(_: &OnDisk) -> Result<String> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("could not read random bytes")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The crypto store's file in a store folder: it holds the device's keys. The name is
/// matrix-sdk-sqlite 0.21.0's own, which it does not export (a test checks it).
pub(super) const CRYPTO_DB: &str = "matrix-sdk-crypto.sqlite3";

/// Said when a start (or a login again) finds the store, which would not open, still
/// open after all, and so sets none of its caches aside ([`open_store`]).
pub(super) const STORE_IN_USE: &str =
    "The local store is still in use; nothing was changed. Try again in a moment.";

/// The error of [`open_store`] when the store is still open: the start says
/// [`STORE_IN_USE`] and nothing more.
#[derive(Debug)]
pub(super) struct StoreInUse;

impl std::fmt::Display for StoreInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(STORE_IN_USE)
    }
}

impl std::error::Error for StoreInUse {}

/// Opens the saved session's stores. If they do not open, the caches are set aside
/// (never deleted) and the stores tried once more: a damaged cache is no reason to log
/// in again. Whether they were set aside; the error of the first try if the second
/// fails too, with the caches back in place; [`StoreInUse`] if a file of the store is
/// still open after the first try (then nothing is moved).
pub(super) async fn open_store(
    paths: &Paths,
    homeserver: &str,
    passphrase: &str,
    back_pagination: bool,
    slot: Option<&crate::matrix::ActiveClientSlot>,
) -> Result<((Client, CryptoHandle), bool)> {
    let err =
        match offline_client_tracked(paths, homeserver, passphrase, back_pagination, slot).await {
            Ok(opened) => return Ok((opened, false)),
            Err(err) => err,
        };
    // What the first try opened closes after it failed; the caches move once it has
    // ([`super::closing::open_in`]).
    if !until_closed(&paths.store_dir()).await {
        tracing::warn!(
            why = %crate::logsafe::kind_any(&err),
            "the store's caches were not set aside: the store is still open"
        );
        return Err(StoreInUse.into());
    }
    let files = paths.clone();
    let Some(aside) = on_disk(move |disk| move_caches_aside(disk, &files)).await else {
        return Err(err);
    };
    match offline_client_tracked(paths, homeserver, passphrase, back_pagination, slot).await {
        Ok(opened) => {
            tracing::warn!(
                why = %crate::logsafe::kind_any(&err),
                "the store's caches would not open: set aside, the store opened without them"
            );
            Ok((opened, true))
        }
        Err(_) => {
            // As above, for what the second try opened: the caches go back where it
            // made new ones.
            if !until_closed(&paths.store_dir()).await {
                tracing::warn!("the store was still open when its caches went back");
            }
            let files = paths.clone();
            on_disk(move |disk| put_caches_back(disk, &files, aside, true)).await;
            Err(err)
        }
    }
}

/// Whether the store folder holds the device's keys: a crypto store file that is not
/// empty. Without one, opening the store would make a new, empty crypto store: new
/// identity keys for an old device. An error when it cannot be told just now (the
/// folder cannot be read): then nothing is decided by it.
pub(super) fn store_has_keys(_: &OnDisk, paths: &Paths) -> std::io::Result<bool> {
    match std::fs::metadata(paths.store_dir().join(CRYPTO_DB)) {
        Ok(meta) => Ok(meta.is_file() && meta.len() > 0),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Said when the store's keys cannot be looked for just now.
pub(super) const STORE_UNREADABLE: &str = "The local store could not be read just now; it was kept as \
     it is. Try again once it can be.";

#[cfg(test)]
mod tests;
