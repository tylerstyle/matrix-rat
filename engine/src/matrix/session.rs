//! Logging in, and keeping the session on disk between runs.

use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::authentication::oauth::{
    ClientId, ClientRegistrationData, OAuthSession, UserSession,
};
use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::ruma::api::client::session::login;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedDeviceId, UserId};
use matrix_sdk::utils::local_server::LocalServerBuilder;
use matrix_sdk::{AuthSession, Client, reqwest};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;
use url::Url;

pub use super::auth::{
    ActiveSession, Blocked, Hold, ReauthDecision, ReauthKind, ReauthOutcome, ReauthTarget,
    RestoreOutcome, verify_reauth_identity,
};
use super::auth::{format, other_account, renews, same_account};
use super::crypto_handle::CryptoHandle;
use super::keyring::{
    KeyringBackend, KeyringKey, PassphraseFileStore, ResolvePassphraseError, SecretServiceKeyring,
    SecretStoreMode, prepare_passphrase_for_save, resolve_passphrase, write_and_verify_keyring,
};
use super::saving::{LOGOUT_MOST, NotKept, Saving, password_login, session_of};
use super::{MatrixEvent, WorkerOptions};
use crate::paths::Paths;

pub(super) mod by_code;
#[cfg(test)]
mod https_tests;
#[cfg(test)]
mod not_kept_tests;
#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod tls_front;
#[cfg(test)]
mod waiting_tests;

const DEVICE_NAME: &str = "matrix-rat";
/// Shown to the user by the homeserver during a browser login.
const CLIENT_URI: &str = "https://github.com/tylerstyle/matrix-rat";

fn is_false(value: &bool) -> bool {
    !*value
}

/// What is written to `session.json` (mode 0600).
/// Intentionally omits `#[derive(Debug)]` so secrets cannot be printed by debug logs.
#[derive(Serialize, Deserialize)]
struct Saved {
    homeserver: String,
    /// Encrypts the local SDK stores when stored on disk; `None` when held in the OS keyring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    soft_logout: bool,
    auth: SavedAuth,
    /// Only in the session file of a store set aside whose keyring entry a new login of
    /// the same account and device took over: the profile part of the name of the entry
    /// that holds its passphrase now ([`aside_keyring_profile`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keyring_profile: Option<String>,
    /// Whether what waited in the send queue came back in a later session
    /// ([`mark_queue_taken`]). `false` from the end of a session on, none where an older build
    /// ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_taken: Option<bool>,
    /// The drafts in the store come back in a later session too: this build saw the session
    /// end, for good or until a login again (which may bring a new device, and set the store
    /// aside). An older build ended it otherwise: what became of its drafts nobody can tell.
    #[serde(default, skip_serializing_if = "is_false")]
    gives_drafts: bool,
    /// When it was set aside, in milliseconds since 1970: later than any other here
    /// ([`date_aside`]). None if an older build did it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    set_aside_at: Option<u64>,
}

/// The keyring entry of the passphrase `saved` names (where it is not in the file).
fn saved_key(saved: &Saved, profile: &str) -> KeyringKey {
    saved
        .auth
        .target(&saved.homeserver)
        .keyring_key(saved.keyring_profile.as_deref().unwrap_or(profile))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SavedAuth {
    Password {
        session: MatrixSession,
    },
    Browser {
        client_id: String,
        session: UserSession,
    },
    /// Soft-logged-out state: expired tokens are dropped while keeping identity metadata and
    /// passphrase placement for re-authentication.
    Reauth {
        target: ReauthTarget,
    },
    /// The server ended the session for good: the tokens are gone, but the file stays
    /// with the store, as the passphrase it holds (or the keyring entry it names, which
    /// stays too) is the only way to open the store again. The next login sets both
    /// aside together ([`move_aside_store`]). A kind of its own, so that an older build
    /// takes the file for damaged rather than for a soft logout of a device that no
    /// longer exists.
    Ended {
        target: ReauthTarget,
    },
}

/// Up to 1.8 a login by the browser was saved as one with a password. Its tokens cannot
/// be renewed (the client id they need was not kept), but it can be told by them where
/// the account service is the Matrix Authentication Service, as on matrix.org: the
/// browser then renews the login, with the same device and store. (Let run until the
/// service refuses to renew the tokens, it would have ended for good.)
fn browser_login_in_disguise(session: &MatrixSession) -> bool {
    let refresh = session.tokens.refresh_token.as_deref();
    refresh.is_some_and(|token| token.starts_with("mar_"))
}

impl SavedAuth {
    /// Whether this device has to log in again before its store is opened.
    fn waits_for_a_login(&self) -> bool {
        match self {
            Self::Password { session } => browser_login_in_disguise(session),
            Self::Browser { .. } => false,
            Self::Reauth { .. } | Self::Ended { .. } => true,
        }
    }

    fn target(&self, homeserver: &str) -> ReauthTarget {
        match self {
            Self::Password { session } => ReauthTarget {
                homeserver: homeserver.to_owned(),
                user_id: session.meta.user_id.to_string(),
                device_id: session.meta.device_id.to_string(),
                kind: if browser_login_in_disguise(session) {
                    ReauthKind::Browser
                } else {
                    ReauthKind::Password
                },
                client_id: None,
            },
            Self::Browser { client_id, session } => ReauthTarget {
                homeserver: homeserver.to_owned(),
                user_id: session.meta.user_id.to_string(),
                device_id: session.meta.device_id.to_string(),
                kind: ReauthKind::Browser,
                client_id: Some(client_id.clone()),
            },
            Self::Reauth { target } | Self::Ended { target } => target.clone(),
        }
    }
}

/// Held only by code that runs on the blocking threads: [`on_disk`] makes one for each
/// step it runs (and the tests make their own). Every step of the session's disk work
/// (reading or writing the session file, which is flushed to the disk, renames, listing
/// a folder) takes it, so that none of them can be called from the worker's async code,
/// where it would hold up every task of that thread until the disk is done.
struct OnDisk(());

/// Runs `step`, one whole step of the session's disk work, on the blocking threads, and
/// waits for it without holding up the async ones. A step that panicked panics here, as
/// it would have in place.
async fn on_disk<T, F>(step: F) -> T
where
    F: FnOnce(&OnDisk) -> T + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(move || step(&OnDisk(()))).await {
        Ok(done) => done,
        Err(stopped) => match stopped.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // Not run: the runtime is shutting down, and the task that waits with it.
            Err(_) => std::future::pending().await,
        },
    }
}

/// The session file, as the place of the passphrase where it is not in the keyring:
/// each read and write is a step on the blocking threads.
struct DiskSessionFile(PathBuf);

impl PassphraseFileStore for DiskSessionFile {
    async fn read_passphrase(&self) -> std::result::Result<Option<String>, String> {
        let path = self.0.clone();
        on_disk(move |_| {
            let json = std::fs::read(&path).map_err(|err| err.to_string())?;
            let saved: Saved = serde_json::from_slice(&json).map_err(|err| err.to_string())?;
            Ok(saved.passphrase)
        })
        .await
    }

    async fn write_passphrase(
        &mut self,
        passphrase: Option<&str>,
    ) -> std::result::Result<(), String> {
        let (path, passphrase) = (self.0.clone(), passphrase.map(str::to_owned));
        on_disk(move |disk| {
            let json = std::fs::read(&path).map_err(|err| err.to_string())?;
            let mut saved: Saved = serde_json::from_slice(&json).map_err(|err| err.to_string())?;
            saved.passphrase = passphrase;
            write_saved(disk, &path, &saved).map_err(|err| err.to_string())
        })
        .await
    }
}

/// Encryption choices shared by every client. Message keys missing for a message are
/// fetched from the server-side backup when this device can use it (after recovery or
/// verification). Cross-signing is never set up behind the user's back: creating an
/// account's identity is an explicit action.
fn encryption_settings() -> EncryptionSettings {
    EncryptionSettings {
        auto_enable_cross_signing: false,
        backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        auto_enable_backups: false,
    }
}

/// Whether what is sent to `homeserver`, as the user typed it or a session was saved with
/// it, goes over https alone: always, but where that address itself says `http://`.
fn https_only(homeserver: &str) -> bool {
    !Url::parse(homeserver).is_ok_and(|url| url.scheme() == "http")
}

/// What sends the requests of a client; with `https_only` it sends none over plain http,
/// wherever the server or one of its answers leads. Otherwise the settings are those the
/// SDK gives its own (matrix-sdk 0.21, `HttpSettings::make_client`; the time for one
/// request is that of [`super::requests`]' policies, which leave it at the SDK's).
pub(super) fn http_client(https_only: bool) -> reqwest::ClientBuilder {
    let client = reqwest::Client::builder()
        .user_agent("matrix-rust-sdk")
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .http2_keep_alive_interval(Duration::from_secs(10))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(true)
        .timeout(Duration::from_secs(30))
        .https_only(https_only);
    // The https address of the tests' server has no certificate to check.
    #[cfg(test)]
    let client = client.tls_danger_accept_invalid_certs(true);
    client
}

/// The server a login is made at.
#[derive(Clone, Copy)]
enum LoginAt<'a> {
    /// As the user typed it.
    Typed(&'a str),
    /// Of the session that is logged in again. Saved with `http://`, it counts as typed
    /// so: nobody can type anything there.
    Again(&'a str),
}

impl LoginAt<'_> {
    fn address(&self) -> &str {
        match self {
            Self::Typed(address) | Self::Again(address) => address,
        }
    }

    /// Why no login came of it: `otherwise`, unless `err` is that the server led to plain
    /// http.
    fn failed(&self, err: &(dyn std::error::Error + 'static), otherwise: String) -> anyhow::Error {
        if crate::logsafe::kind(err) == crate::logsafe::PLAIN_HTTP {
            self.plain_http(None).into()
        } else {
            anyhow!(otherwise)
        }
    }

    fn plain_http(&self, at: Option<&Url>) -> PlainHttp {
        match self {
            Self::Typed(_) => PlainHttp::Typed {
                at: at
                    .filter(|url| {
                        // One to type, that shows whose server it is.
                        url.scheme() == "http"
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                    .map(|url| url.as_str().trim_end_matches('/').to_owned())
                    .filter(|at| at.len() <= PlainHttp::SHOWN_MOST),
            },
            Self::Again(_) => PlainHttp::Again,
        }
    }
}

/// There is no login, as the server leads to an address on plain http that nobody typed.
/// Its text is for the login screen; the log has [`crate::logsafe::PLAIN_HTTP`] for it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum PlainHttp {
    /// `at`: that address, where the server's settings name one that can be typed.
    Typed {
        at: Option<String>,
    },
    Again,
}

impl PlainHttp {
    /// A longer address is not shown.
    const SHOWN_MOST: usize = 100;
}

/// Hand-written: the address stays out of logs.
impl std::fmt::Debug for PlainHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlainHttp")
    }
}

impl std::fmt::Display for PlainHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let at = match self {
            Self::Typed { at: Some(at) } => at,
            Self::Typed { at: None } | Self::Again => "http://",
        };
        write!(
            f,
            "This server points to an unencrypted address ({at}), so nothing was sent to it. "
        )?;
        f.write_str(match self {
            Self::Typed { at: Some(_) } => {
                "To log in there all the same, type that address as the homeserver."
            }
            Self::Typed { at: None } => {
                "To log in there all the same, type your server's address with http:// in front."
            }
            Self::Again => "Your session and its keys are kept: try again later.",
        })
    }
}

impl std::error::Error for PlainHttp {}

/// For authentication before committing to a local store: probes homeserver / runs login in
/// memory so failed attempts or mismatched re-auths never touch `<data>/store`.
///
/// Unless the address is on plain http itself ([`https_only`]), the client is at one on
/// https and sends nothing over plain http. Where the server's settings name such an
/// address, the login is made at the one it was given, if that is a homeserver itself;
/// [`PlainHttp`] if not. It stays there: an address that comes with the answer to a login
/// is not taken.
async fn discover_memory_client(at: LoginAt<'_>) -> Result<Client> {
    discover_within(at, super::requests::STEP).await
}

/// `at_itself`: how long the address itself is asked whether it is a homeserver, after its
/// settings have named another.
async fn discover_within(at: LoginAt<'_>, at_itself: Duration) -> Result<Client> {
    let homeserver = at.address();
    if let Some(msg) = super::auth::homeserver_syntax_error(homeserver) {
        bail!("{msg}");
    }
    let https_only = https_only(homeserver);
    let http = https_only
        .then(|| http_client(true).build())
        .transpose()
        .context("could not set up https")?;
    let on_https = |client: &Client| client.homeserver().scheme() == "https";
    let named = match memory_client(homeserver, http.clone(), true).await {
        Ok(client) if !https_only || on_https(&client) => return Ok(client),
        Ok(client) => client.homeserver(),
        // Its settings could not be had; the SDK has asked the address itself then.
        Err(err) if crate::logsafe::kind(&err) == crate::logsafe::PLAIN_HTTP => {
            return Err(at.plain_http(None).into());
        }
        Err(err) => {
            return Err(err).with_context(|| format!("could not reach homeserver {homeserver:?}"));
        }
    };
    match crate::rt::timeout(at_itself, memory_client(homeserver, http, false)).await {
        Ok(Ok(client)) if on_https(&client) => Ok(client),
        _ => Err(at.plain_http(Some(&named)).into()),
    }
}

/// A client in memory for the server at `homeserver`: the one its settings name with
/// `settings`, else that very address. `http` sends its requests, if it is not the SDK's
/// own that does.
async fn memory_client(
    homeserver: &str,
    http: Option<reqwest::Client>,
    settings: bool,
) -> std::result::Result<Client, matrix_sdk::ClientBuildError> {
    let mut builder = Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .disable_well_known_lookup(!settings)
        .respect_login_well_known(false)
        .request_config(super::requests::config())
        .with_encryption_settings(encryption_settings())
        .with_threading_support(super::threads::SUPPORT)
        .handle_refresh_tokens();
    if let Some(http) = http {
        builder = builder.http_client(http);
    }
    builder.build().await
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

fn store_config_in(dir: &Path, passphrase: &str) -> matrix_sdk::SqliteStoreConfig {
    matrix_sdk::SqliteStoreConfig::new(dir)
        .passphrase(Some(passphrase))
        .pool_max_size(SQLITE_POOL_MAX_SIZE)
}

/// Said when the stores of a session do not open.
const STORES_NOT_OPENED: &str = "could not open the local stores";

/// For a saved session: uses the known URL and makes no network request, so the app
/// starts from its local stores even when offline.
///
/// `back_pagination`: with the SDK's back-pagination queue (see
/// [`WorkerOptions::back_pagination`]), which cannot be added later.
#[cfg(test)]
pub(super) async fn offline_client(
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
pub(super) async fn offline_client_tracked(
    paths: &Paths,
    homeserver: &str,
    passphrase: &str,
    back_pagination: bool,
    slot: Option<&super::ActiveClientSlot>,
) -> Result<(Client, CryptoHandle)> {
    open_client(Opening {
        dir: paths.store_dir(),
        search_dir: Some(paths.search_dir()),
        homeserver,
        passphrase,
        back_pagination,
        http: None,
        requests: super::requests::config(),
        slot,
    })
    .await
}

/// Stores on disk, and the client that is to use them.
struct Opening<'a> {
    /// The folder of the four stores.
    dir: PathBuf,
    /// The folder of the search index. Without one the client keeps an empty one in
    /// memory.
    search_dir: Option<PathBuf>,
    homeserver: &'a str,
    passphrase: &'a str,
    /// See [`WorkerOptions::back_pagination`].
    back_pagination: bool,
    /// What sends its requests, where the address alone does not say it ([`https_only`]).
    http: Option<reqwest::Client>,
    /// How often its requests are tried.
    requests: matrix_sdk::config::RequestConfig,
    slot: Option<&'a super::ActiveClientSlot>,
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
/// be closed ([`open_in`]), which only sees a database once it is open. Those that
/// opened are closed before a failed open returns ([`close_opened`]).
///
/// The crypto store goes to the client whole, as the builder would make it; what comes
/// back with the client is a weak way to it ([`CryptoHandle`]), which holds nothing open.
///
/// A session saved with an https address sends nothing over plain http, wherever an answer
/// of the server leads; one saved with `http://` goes on as it is.
async fn open_client(opening: Opening<'_>) -> Result<(Client, CryptoHandle)> {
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
pub(super) async fn test_profile(homeserver: &str, tag: &str) -> (Paths, Client, CryptoHandle) {
    use matrix_sdk::authentication::matrix::MatrixSession;
    let root = super::test_folder(tag);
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
            user_id: super::spaces::fake::ME.try_into().unwrap(),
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

/// Ends the session of [`test_profile`] as [`close`] does: whether no store stayed open.
#[cfg(test)]
pub(super) async fn test_profile_closes(client: Client, paths: &Paths) -> bool {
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

fn generate_passphrase(disk: &OnDisk) -> Result<String> {
    random_hex::<32>(disk)
}

/// `N` random bytes, as hex.
fn random_hex<const N: usize>(_: &OnDisk) -> Result<String> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("could not read random bytes")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Where a store set aside at a new login goes: `<data>/store.previous.<n>`, `n` from
/// 1, the first name that is free. Each holds the store (`store/`) with the session file
/// that opens it (`session.json`): its passphrase, or the name of the keyring entry
/// that holds it, which is kept. Such a folder opens as a data folder of its own
/// ([`set_aside_paths`]). An older build's `store.previous` (whose passphrase is gone)
/// is left as it is.
const ASIDE: &str = "store.previous";

/// The crypto store's file in a store folder: it holds the device's keys. The name is
/// matrix-sdk-sqlite 0.21.0's own, which it does not export (a test checks it).
const CRYPTO_DB: &str = "matrix-sdk-crypto.sqlite3";

/// The store's caches, which the SDK fills again from the server: its event cache and
/// its media store.
const CACHE_DBS: [&str; 2] = [
    matrix_sdk::EVENT_CACHE_STORE_DATABASE_NAME,
    matrix_sdk::MEDIA_STORE_DATABASE_NAME,
];

/// Said when a restore set the caches aside: the session runs on.
const CACHES_SET_ASIDE: &str = "The local message and media cache would not open, so it was \
     set aside and starts empty: messages and pictures load again from the server.";

/// Where caches that would not open are kept: `store/damaged-cache.<n>`, `n` from 1, the
/// first name that is free. They go with the store (set aside at a login, deleted at a
/// logout).
fn damaged_cache_dir(paths: &Paths, n: usize) -> PathBuf {
    paths.store_dir().join(format!("damaged-cache.{n}"))
}

/// Whether `name` is one of a cache database's files (with its journal files).
fn is_cache_file(name: &str) -> bool {
    CACHE_DBS.iter().any(|db| {
        name.strip_prefix(db)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    })
}

/// The caches that are set aside, to put back if the store does not open without them.
struct CachesAside {
    dir: PathBuf,
    moved: Vec<String>,
}

/// Moves the store's cache databases (and their journals) into a free damaged-cache
/// folder. None, with nothing changed, if there are none, every name is taken, or one
/// could not be moved (a journal that is gone by its turn is left out).
fn move_caches_aside(disk: &OnDisk, paths: &Paths) -> Option<CachesAside> {
    let store = paths.store_dir();
    let mut names: Vec<String> = std::fs::read_dir(&store)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_cache_file(name))
        .collect();
    // Journals first, each database last: cut short, a database stays without its
    // journal (as of its last checkpoint), never a journal without its database (it
    // would be played into a new one).
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    move_named_aside(disk, paths, names)
}

/// Moves the cache files `names` (journals first) into a free damaged-cache folder; see
/// [`move_caches_aside`].
fn move_named_aside(disk: &OnDisk, paths: &Paths, names: Vec<String>) -> Option<CachesAside> {
    let store = paths.store_dir();
    if names.is_empty() {
        return None;
    }
    // Free: nothing at all by that name (a link that leads nowhere takes it too).
    let dir = (1..=crate::storage::ASIDE_MOST)
        .map(|n| damaged_cache_dir(paths, n))
        .find(|dir| {
            matches!(
                std::fs::symlink_metadata(dir),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            )
        })?;
    std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let mut aside = CachesAside {
        dir,
        moved: Vec::new(),
    };
    for name in names {
        match std::fs::rename(store.join(&name), aside.dir.join(&name)) {
            Ok(()) => aside.moved.push(name),
            // A journal that its connection deleted as it closed, after the list was
            // made: written into its database, nothing of it is left to move. Where
            // what is open cannot be told ([`open_in`], off Linux), the move does not
            // wait for that.
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && !CACHE_DBS.contains(&name.as_str()) => {}
            Err(_) => {
                put_caches_back(disk, paths, aside, false);
                return None;
            }
        }
    }
    Some(aside)
}

/// The caches go back as they were: one could not be moved (`tried: false`; nothing
/// was made in their place), or the store did not open without them either (`tried`).
/// Then what the try made in their place goes first, every cache file in the store
/// (an empty cache, its journals: a journal of another database beside them would be
/// played into them); all of theirs were moved.
fn put_caches_back(_: &OnDisk, paths: &Paths, aside: CachesAside, tried: bool) {
    let store = paths.store_dir();
    if tried && let Ok(entries) = std::fs::read_dir(&store) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_cache_file(&name) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    // Each database first, then its journals (see `move_caches_aside`).
    let mut moved = aside.moved;
    moved.sort_by_key(String::len);
    for name in &moved {
        let _ = std::fs::rename(aside.dir.join(name), store.join(name));
    }
    // Only when it is empty: a cache that did not go back stays in it.
    let _ = std::fs::remove_dir(&aside.dir);
}

/// The longest the work on a store's folder waits for the store to be closed
/// ([`until_closed`]): a session's end for its own stores, a login for those of the
/// session before, a restore for what its first try opened.
pub(super) const CLOSE_MOST: Duration = Duration::from_secs(5);

/// How often [`until_closed`] looks again.
const CLOSE_LOOK: Duration = Duration::from_millis(10);

/// Said when a login finds the store of the session before still open.
const STORE_STILL_OPEN: &str = "The local store of the session before is still in use; \
     nothing was changed. Try again in a moment.";

/// Said when a start (or a login again) finds the store, which would not open, still
/// open after all, and so sets none of its caches aside ([`open_store`]).
const STORE_IN_USE: &str =
    "The local store is still in use; nothing was changed. Try again in a moment.";

/// The error of [`open_store`] when the store is still open: the start says
/// [`STORE_IN_USE`] and nothing more.
#[derive(Debug)]
struct StoreInUse;

impl std::fmt::Display for StoreInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(STORE_IN_USE)
    }
}

impl std::error::Error for StoreInUse {}

/// Whether a file in `dir` (below it, not `dir` itself) is open in this process; `None`
/// where that cannot be told (without `/proc`, as off Linux, or without `dir`). A file
/// deleted while open counts: what holds it may still use its name.
///
/// A store's folder waits for this before it is moved or deleted. The SDK closes a
/// store's SQLite connections on the blocking threads after the client that held them
/// is gone (`deadpool-sync` drops each one there, unawaited), and the last one to close
/// writes the journal (`-wal`) into the database, then deletes the journal's files by
/// their names. Moved or deleted before that, a store would get the journal written
/// into a damaged copy that was set aside (which makes it whole again), a database made
/// again in a folder that is being deleted (which then stays), or the journal of the new
/// store made in its place deleted from under it.
fn open_in(disk: &OnDisk, dir: &Path) -> Option<bool> {
    let dir = std::fs::canonicalize(dir).ok()?;
    open_below(disk, &dir)
}

/// Whether a file below `dir`, a path as the system names it (no link in it), is open in
/// this process, also one deleted since (by the name it had); `None` without `/proc`.
fn open_below(_: &OnDisk, dir: &Path) -> Option<bool> {
    let fds = std::fs::read_dir("/proc/self/fd").ok()?;
    Some(fds.flatten().any(|fd| {
        std::fs::read_link(fd.path()).is_ok_and(|file| file != dir && file.starts_with(dir))
    }))
}

/// [`open_below`], for the worker's tests: whether a store a logout deleted is still
/// open.
#[cfg(test)]
pub(super) async fn store_open_below(dir: PathBuf) -> Option<bool> {
    on_disk(move |disk| open_below(disk, &dir)).await
}

/// Waits until no file in `dir` is open in this process ([`open_in`]), at most
/// [`CLOSE_MOST`]: whether none is (or that cannot be told).
///
/// A connection that one of the SDK's own tasks is just opening is not seen: it has no
/// file yet, and opens a moment later all the same. (Nor does `Client::pause` wait for it:
/// the SDK's pool counts a connection once it is open, matrix-sdk 0.21.) It reads and
/// closes again, so a store that stays where it is takes no harm.
pub(super) async fn until_closed(dir: &Path) -> bool {
    let deadline = crate::time::Instant::now() + CLOSE_MOST;
    loop {
        let folder = dir.to_owned();
        if on_disk(move |disk| open_in(disk, &folder)).await != Some(true) {
            return true;
        }
        if crate::time::Instant::now() >= deadline {
            return false;
        }
        crate::rt::sleep(CLOSE_LOOK).await;
    }
}

/// Closes the stores of `client`, at most [`CLOSE_MOST`]. A closed store refuses
/// everyone, also the SDK's own tasks, which may hold the client a while after its
/// session ended (its encryption setup asks the server): none of them opens a database
/// again, or writes into one, once the session is over.
async fn pause(client: &Client) {
    match crate::rt::timeout(CLOSE_MOST, client.pause()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not close the stores");
        }
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not close the stores");
        }
    }
}

/// Closes the stores of `client`, whose files are in `store` ([`pause`]), lets the
/// client go, and waits until those files are closed ([`until_closed`]): whether they
/// are.
async fn close_stores(client: Client, store: &Path) -> bool {
    pause(&client).await;
    drop(client);
    until_closed(store).await
}

/// Ends a session here, whatever comes next (a logout deletes its stores, a login sets
/// them aside, a restore opens them again): when this returns, its stores are closed and
/// so are their files ([`close_stores`]), unless either took longer than [`CLOSE_MOST`].
pub async fn close(paths: &Paths, active: ActiveSession) {
    if !close_stores(active.client, &paths.store_dir()).await {
        tracing::warn!("the stores of a session that ended were still open");
    }
}

/// [`close`], for a session whose search index is deleted next with its stores (a
/// logout, an expired session): the index is closed too, and its rooms' folders
/// deleted, before the client goes ([`clear_index`]). The SDK's own tasks may hold the
/// client a while longer, and with it the index of each room it opened, which writes
/// into the room's folder whenever it is given events; the folder of the index would
/// then be made again, or stay half deleted. When this returns, no file of the index is
/// open either, unless that took longer than [`CLOSE_MOST`].
pub async fn close_for_good(paths: &Paths, active: ActiveSession) {
    let client = active.client;
    pause(&client).await;
    clear_index(&client).await;
    drop(client);
    if !until_closed(&paths.store_dir()).await {
        tracing::warn!("the stores of a session that ended were still open");
    }
    if !until_closed(&paths.search_dir()).await {
        tracing::warn!("the search index of a session that ended was still open");
    }
}

/// Closes the search index of `client` and deletes its rooms' folders
/// ([`delete_index`]), at most [`CLOSE_MOST`]. The SDK deletes the folders in its async
/// function without leaving the thread, so this is a step on the blocking threads, as
/// all the session's disk work is ([`on_disk`]): a folder that will not go holds one of
/// those, never a thread the worker's tasks run on, and the session's end goes on
/// without it after [`CLOSE_MOST`].
pub(super) async fn clear_index(client: &Client) {
    let index = client.search_index().clone();
    let runtime = tokio::runtime::Handle::current();
    let cleared = on_disk(move |disk| delete_index(disk, &runtime, &index));
    match crate::rt::timeout(CLOSE_MOST, cleared).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not delete the search index");
        }
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not delete the search index");
        }
    }
}

/// The SDK's [`clear`](matrix_sdk::search_index::SearchIndex::clear) of the search
/// index: it waits until nothing writes into the index, closes the index of every room,
/// and deletes their folders and its mark that the stored events were indexed (any
/// other file in the folder stays).
#[expect(
    clippy::disallowed_methods,
    reason = "a step on the blocking threads, which waits for an async function of the SDK \
              that deletes folders without leaving its thread"
)]
fn delete_index(
    _: &OnDisk,
    runtime: &tokio::runtime::Handle,
    index: &matrix_sdk::search_index::SearchIndex,
) -> std::io::Result<()> {
    runtime.block_on(index.clear())
}

/// Lets a client go whose session does not go on after its stores opened (a step after
/// that failed): its stores are closed first, as at a session's end ([`close_stores`]).
/// The SDK's own tasks may still hold it (once the session was restored, its
/// encryption setup asks the server), and what comes next deletes or opens the stores
/// at once: a logout from the login screen, a try again.
async fn let_go(client: Client, paths: &Paths) {
    if !close_stores(client, &paths.store_dir()).await {
        tracing::warn!("the stores of a session that did not start were still open");
    }
}

/// Opens the saved session's stores. If they do not open, the caches are set aside
/// (never deleted) and the stores tried once more: a damaged cache is no reason to log
/// in again. Whether they were set aside; the error of the first try if the second
/// fails too, with the caches back in place; [`StoreInUse`] if a file of the store is
/// still open after the first try (then nothing is moved).
async fn open_store(
    paths: &Paths,
    homeserver: &str,
    passphrase: &str,
    back_pagination: bool,
    slot: Option<&super::ActiveClientSlot>,
) -> Result<((Client, CryptoHandle), bool)> {
    let err =
        match offline_client_tracked(paths, homeserver, passphrase, back_pagination, slot).await {
            Ok(opened) => return Ok((opened, false)),
            Err(err) => err,
        };
    // What the first try opened closes after it failed; the caches move once it has
    // ([`open_in`]).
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
fn store_has_keys(_: &OnDisk, paths: &Paths) -> std::io::Result<bool> {
    match std::fs::metadata(paths.store_dir().join(CRYPTO_DB)) {
        Ok(meta) => Ok(meta.is_file() && meta.len() > 0),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Said when the store's keys cannot be looked for just now.
const STORE_UNREADABLE: &str = "The local store could not be read just now; it was kept as \
     it is. Try again once it can be.";

/// The folder `<data>/store.previous.<n>`.
fn aside_dir(paths: &Paths, n: usize) -> std::path::PathBuf {
    paths.data_dir.join(format!("{ASIDE}.{n}"))
}

/// The first `store.previous.<n>` that is free; none once [`crate::storage::ASIDE_MOST`]
/// are taken: then nothing is set aside (and nothing deleted to make room).
fn free_aside(_: &OnDisk, paths: &Paths) -> Option<std::path::PathBuf> {
    (1..=crate::storage::ASIDE_MOST)
        .map(|n| aside_dir(paths, n))
        .find(|dir| {
            matches!(
                std::fs::symlink_metadata(dir),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            )
        })
}

/// The stores set aside at earlier logins, as data folders of their own: a store there
/// opens with [`offline_client`] and the passphrase its session file holds (or names).
fn set_aside_paths(_: &OnDisk, paths: &Paths) -> Vec<Paths> {
    (1..=crate::storage::ASIDE_MOST)
        .map(|n| aside_dir(paths, n))
        .filter(|dir| dir.join("store").is_dir())
        .map(|dir| Paths {
            data_dir: dir,
            ..paths.clone()
        })
        .collect()
}

/// Writes a folder's list of names to the disk: a rename in it holds after a power cut.
fn sync_dir(_: &OnDisk, dir: &Path) {
    if let Ok(folder) = std::fs::File::open(dir) {
        let _ = folder.sync_all();
    }
}

/// Where the store goes at a new login, if there is one: the first free
/// `store.previous.<n>`. An error, with nothing changed, once every name is taken:
/// nothing is deleted to make room.
fn aside_for(disk: &OnDisk, paths: &Paths) -> Result<Option<PathBuf>> {
    if !paths.store_dir().exists() {
        return Ok(None);
    }
    free_aside(disk, paths).map(Some).ok_or_else(|| {
        anyhow!(
            "{} stores of earlier logins are kept in matrix-rat's data folder already \
             (store.previous.1 and on). Move some of them elsewhere, then log in again.",
            crate::storage::ASIDE_MOST
        )
    })
}

/// The profile part of the name of the keyring entry that keeps the passphrase of the
/// store set aside in `aside`, where a new login of the same account and device takes
/// over the entry it had: `<profile>/store.previous.<n>-<random>`. No profile is named
/// so (their names have no '/'). The random part keeps it from any entry made for a
/// store that was in that folder before and was moved by hand.
fn aside_keyring_profile(disk: &OnDisk, profile: &str, aside: &Path) -> Result<String> {
    let name = aside
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(format!("{profile}/{name}-{}", random_hex::<8>(disk)?))
}

/// Whether a login in `mode` writes its passphrase into the keyring (the entry it takes
/// over then is written over).
fn login_takes_entry<K: KeyringBackend>(mode: SecretStoreMode, keyring: &K) -> bool {
    match mode {
        SecretStoreMode::File => false,
        SecretStoreMode::Keyring => true,
        SecretStoreMode::Auto => keyring.is_auto_allowed(),
    }
}

/// The stores set aside whose session file names the keyring entry `key` for their
/// passphrase.
fn set_asides_naming(disk: &OnDisk, paths: &Paths, key: &KeyringKey) -> Vec<PathBuf> {
    set_aside_paths(disk, paths)
        .into_iter()
        .filter(|aside| {
            read_saved(disk, aside).is_some_and(|saved| {
                saved.passphrase.is_none() && saved_key(&saved, &paths.profile) == *key
            })
        })
        .map(|aside| aside.data_dir)
        .collect()
}

/// Before the keyring entry `key` is written over or deleted (a new login takes it, a
/// passphrase moves into or out of the keyring): each store set aside whose session
/// file names that entry (one put into a `store.previous.<n>` by hand, as the way back
/// to an earlier store leaves the newer one) gets what the entry holds in an entry of
/// its own, as the store a login sets aside does; with `to_files` (the user keeps
/// passphrases in files) in its session file instead. A copy that cannot go into the
/// keyring is an error, never a file. Each store is done whole before the next, so an
/// error leaves every store openable, and the entry is then left as it is.
async fn keep_entry_of_set_asides<K: KeyringBackend>(
    paths: &Paths,
    key: &KeyringKey,
    to_files: bool,
    keyring: &K,
    saving: &Saving,
) -> Result<()> {
    // The stores that name the entry, each with the name of an entry of its own where
    // the passphrases stay in the keyring.
    let named = {
        let (files, key) = (paths.clone(), key.clone());
        on_disk(move |disk| {
            set_asides_naming(disk, &files, &key)
                .into_iter()
                .map(|dir| {
                    let own = (!to_files)
                        .then(|| aside_keyring_profile(disk, &files.profile, &dir))
                        .transpose()?;
                    Ok((dir, own))
                })
                .collect::<Result<Vec<_>>>()
        })
        .await?
    };
    if named.is_empty() {
        return Ok(());
    }
    let passphrase = keyring.read(key).await.map_err(|err| {
        anyhow!(
            "could not read the passphrase of stores kept from an earlier login from the \
             keyring: {err}. Nothing was changed; try again once the keyring is open."
        )
    })?;
    // An empty entry: there is nothing in it to lose.
    let Some(passphrase) = passphrase.map(zeroize::Zeroizing::new) else {
        return Ok(());
    };
    saving.begins();
    for (dir, own) in named {
        let place = match own {
            None => Carried::File(passphrase.clone()),
            Some(own) => {
                let own = KeyringKey::new(own, &key.user_id, &key.device_id);
                if let Err(err) = write_and_verify_keyring(keyring, &own, &passphrase).await {
                    let _ = keyring.delete(&own).await;
                    bail!("could not store passphrase in keyring: {err}");
                }
                Carried::Keyring(own.profile)
            }
        };
        let file = dir.join("session.json");
        on_disk(move |disk| keep_carried(disk, &file, &place))
            .await
            .context("could not keep the passphrase of the old stores")?;
    }
    Ok(())
}

/// Whether resolving the saved passphrase in `mode` moves it into the keyring (from the
/// session file) or out of it (into the file): then the entry `key` is written over or
/// deleted.
fn moves_passphrase<K: KeyringBackend>(mode: SecretStoreMode, keyring: &K, saved: &Saved) -> bool {
    match saved.passphrase {
        Some(_) => login_takes_entry(mode, keyring),
        None => mode == SecretStoreMode::File,
    }
}

/// The mode that leaves the saved passphrase where it is: no move this time.
fn mode_in_place(saved: &Saved) -> SecretStoreMode {
    if saved.passphrase.is_some() {
        SecretStoreMode::File
    } else {
        SecretStoreMode::Keyring
    }
}

/// Where the passphrase of a store set aside is kept when the new login takes over the
/// keyring entry that held it (the same account and device).
enum Carried {
    /// In a keyring entry of its own: this is the profile part of its name.
    Keyring(String),
    /// In the set-aside session file: where the passphrases go to files (the user's
    /// `secret_store = "file"`), as a session file holds its passphrase then.
    File(zeroize::Zeroizing<String>),
}

/// Notes in the set-aside session file `file` where its passphrase is now.
fn keep_carried(disk: &OnDisk, file: &Path, carried: &Carried) -> Result<()> {
    let json = std::fs::read(file)?;
    let mut saved: Saved = serde_json::from_slice(&json)?;
    match carried {
        Carried::Keyring(profile) => saved.keyring_profile = Some(profile.clone()),
        Carried::File(passphrase) => saved.passphrase = Some(passphrase.as_str().to_owned()),
    }
    write_saved(disk, file, &saved)
}

/// Notes when `aside` was set aside. A number that is free again is given to the next one, so
/// it does not tell which is older; the date does, also if the clock was set back.
fn date_aside(disk: &OnDisk, paths: &Paths, aside: &Path) -> Result<()> {
    let others = set_aside_paths(disk, paths).into_iter();
    let others = others.filter_map(|files| read_saved(disk, &files)?.set_aside_at);
    let now = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or_default();
    let at = others
        .max()
        .map_or(now, |last| now.max(last.saturating_add(1)));
    write_field(
        disk,
        &aside.join("session.json"),
        "set_aside_at",
        Some(at.into()),
    )
}

/// A new login is a new device, so it starts from empty stores. The previous stores hold
/// encryption keys that may exist nowhere else, so they are set aside in `aside` (from
/// [`aside_for`]), not deleted, and with them the session file that opens them (its
/// passphrase, or the name of the keyring entry that holds it, which the caller keeps).
/// `carried`: where the passphrase of a keyring entry the new login is about to take
/// over went, noted in the set-aside session file so that the store still opens.
/// Whether a store was set aside; on an error everything is where it was.
fn move_aside_store(
    disk: &OnDisk,
    paths: &Paths,
    aside: Option<&Path>,
    carried: Option<&Carried>,
) -> Result<bool> {
    let store = paths.store_dir();
    let session = paths.session_file();
    let set_aside = if let Some(aside) = aside {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(aside)
            .context("could not set the old stores aside")?;
        if let Err(err) = std::fs::rename(&store, aside.join("store")) {
            // The place goes again: it would hold nothing, and take one of the names.
            let _ = std::fs::remove_dir(aside);
            return Err(err).context("could not set the old stores aside");
        }
        if session.exists()
            && let Err(err) = std::fs::rename(&session, aside.join("session.json"))
        {
            // Without its session file the store could not be opened: it goes back.
            let _ = std::fs::rename(aside.join("store"), &store);
            let _ = std::fs::remove_dir(aside);
            return Err(err).context("could not set the old session aside");
        }
        if let Some(carried) = carried
            && let Err(err) = keep_carried(disk, &aside.join("session.json"), carried)
        {
            // Without knowing where its passphrase is the store could not be opened:
            // both go back.
            let _ = std::fs::rename(aside.join("session.json"), &session);
            let _ = std::fs::rename(aside.join("store"), &store);
            let _ = std::fs::remove_dir(aside);
            return Err(err).context("could not keep the passphrase of the old stores");
        }
        // (Without a date it counts as older than all that have one. One without a session file
        // cannot be opened: how old it is makes no difference.)
        if aside.join("session.json").exists() && date_aside(disk, paths, aside).is_err() {
            tracing::warn!("could not date a store set aside");
        }
        sync_dir(disk, aside);
        true
    } else {
        // No store: the session file has nothing left to open.
        let _ = std::fs::remove_file(&session);
        false
    };
    sync_dir(disk, &paths.data_dir);
    let _ = std::fs::remove_dir_all(paths.search_dir());
    Ok(set_aside)
}

fn read_saved(_: &OnDisk, paths: &Paths) -> Option<Saved> {
    let json = std::fs::read(paths.session_file()).ok()?;
    serde_json::from_slice(&json).ok()
}

#[cfg(test)]
fn read_saved_key(disk: &OnDisk, paths: &Paths) -> Option<KeyringKey> {
    let saved = read_saved(disk, paths)?;
    Some(saved_key(&saved, &paths.profile))
}

/// The account a saved session is of.
fn saved_user(saved: &Saved) -> String {
    saved.auth.target(&saved.homeserver).user_id
}

/// The stores set aside of the account `user_id`: those whose session file names it.
/// One whose session file cannot be read is nobody's here: it is kept.
fn own_set_asides(disk: &OnDisk, paths: &Paths, user_id: &str) -> Vec<Paths> {
    set_aside_paths(disk, paths)
        .into_iter()
        .filter(|aside| read_saved(disk, aside).is_some_and(|saved| saved_user(&saved) == user_id))
        .collect()
}

/// How many stores set aside at earlier logins are of the account `user_id`: a logout
/// deletes them with the session ([`clear`]), and its confirmation says so.
pub async fn own_earlier_stores(paths: &Paths, user_id: &str) -> usize {
    // Up to `ASIDE_MOST` small files are read.
    let files = paths.clone();
    let user = user_id.to_owned();
    on_disk(move |disk| own_set_asides(disk, &files, &user).len()).await
}

/// A store set aside whose send queue was not looked into yet (`matrix::waited`).
pub(super) struct LeftQueue {
    /// What the store that took its texts calls it.
    pub name: String,
    /// Its session ended in this build, not in an older one.
    pub ended_here: bool,
    /// See [`Saved::gives_drafts`].
    pub gives_drafts: bool,
    /// What waited in it was taken by a build that knew nothing of its drafts (1.9.4, say, which
    /// was started in between): these are still to come.
    pub only_drafts: bool,
    files: Paths,
}

/// Those of the account `user_id`, the oldest first: the ones without a date, which an older
/// build has set aside, by their numbers, then the others by theirs.
pub(super) async fn left_queues(paths: &Paths, user_id: &str) -> Vec<LeftQueue> {
    let paths = paths.clone();
    let user = user_id.to_owned();
    on_disk(move |disk| {
        let asides = own_set_asides(disk, &paths, &user).into_iter();
        let asides = asides.filter_map(|files| Some((read_saved(disk, &files)?, files)));
        let mut asides: Vec<_> = asides.collect();
        asides.sort_by_key(|(saved, _)| saved.set_aside_at);
        asides
            .into_iter()
            .filter_map(|(saved, files)| {
                let only_drafts = saved.queue_taken == Some(true);
                // (This build takes both, and then both are marked.)
                if only_drafts && !saved.gives_drafts {
                    return None;
                }
                let folder = files.data_dir.file_name()?.to_string_lossy();
                // With the device: a folder moved away by hand leaves its name to the next.
                let device = saved.auth.target(&saved.homeserver).device_id;
                let name = format!("{device}/{folder}");
                Some(LeftQueue {
                    name: match only_drafts {
                        true => super::waited::only_drafts_of(&name),
                        false => name,
                    },
                    ended_here: saved.queue_taken == Some(false),
                    gives_drafts: saved.gives_drafts,
                    only_drafts,
                    files,
                })
            })
            .collect()
    })
    .await
}

/// The state store with the queue, and only that: a client on it would send. `None` if it is
/// not there.
pub(super) async fn open_queue(
    left: &LeftQueue,
) -> Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    open_queue_with(left, &SecretServiceKeyring::new()).await
}

async fn open_queue_with<K: KeyringBackend>(
    left: &LeftQueue,
    keyring: &K,
) -> Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    let files = left.files.clone();
    let (there, saved) = on_disk(move |disk| {
        let there = has_state_store(&files.store_dir());
        (there, read_saved(disk, &files))
    })
    .await;
    // (Nobody is asked for the passphrase of what is not there.)
    if !there? {
        return Ok(None);
    }
    let saved = saved.ok_or_else(|| anyhow!("its session file cannot be read"))?;
    let passphrase = match &saved.passphrase {
        Some(passphrase) => passphrase.clone(),
        None => keyring
            .read(&saved_key(&saved, &left.files.profile))
            .await?
            .ok_or_else(|| anyhow!("its passphrase is not in the keyring"))?,
    };
    open_state_store(&left.files, &zeroize::Zeroizing::new(passphrase)).await
}

/// Whether there is a state store in the folder. Where nobody can tell it is an error: something
/// may wait in it.
fn has_state_store(dir: &Path) -> std::io::Result<bool> {
    match std::fs::metadata(dir.join(matrix_sdk::STATE_STORE_DATABASE_NAME)) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// The state store in these folders, and only that. `None` if it is not there.
pub(super) async fn open_state_store(
    files: &Paths,
    passphrase: &str,
) -> Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    let dir = files.store_dir();
    // (Opened all the same, it would be made.)
    let looked_in = dir.clone();
    if !on_disk(move |_| has_state_store(&looked_in)).await? {
        return Ok(None);
    }
    let config = store_config_in(&dir, passphrase);
    let store = matrix_sdk::SqliteStateStore::open_with_config(&config).await?;
    let store = matrix_sdk_base::store::IntoStateStore::into_state_store(store);
    Ok(Some(store))
}

/// Notes at a store set aside that what waited in it is in a newer one, and its drafts: no start
/// looks into it again. The rest of its session file stays as it is, with what this build does
/// not know. Whether it was written.
pub(super) async fn mark_queue_taken(left: &LeftQueue) -> bool {
    let file = left.files.session_file();
    let marks = [("queue_taken", Some(true.into())), ("gives_drafts", None)];
    on_disk(move |disk| write_fields(disk, &file, marks).is_ok()).await
}

/// Writes one field of a session file, or takes it out.
fn write_field(
    disk: &OnDisk,
    file: &Path,
    field: &str,
    to: Option<serde_json::Value>,
) -> Result<()> {
    write_fields(disk, file, [(field, to)])
}

/// The same with several, at once.
fn write_fields<const N: usize>(
    disk: &OnDisk,
    file: &Path,
    all: [(&str, Option<serde_json::Value>); N],
) -> Result<()> {
    let mut fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&std::fs::read(file)?)?;
    for (field, to) in all {
        match to {
            Some(to) => fields.insert(field.to_owned(), to),
            None => fields.remove(field),
        };
    }
    write_private(disk, file, &serde_json::to_vec_pretty(&fields)?)
}

/// Marks the saved session ended, for when the server no longer accepts it: its tokens
/// go, but the session file stays, with the passphrase of the stores (or the keyring
/// entry that holds it, which stays too), until the next login sets both aside together.
/// Whether that is written ([`Saved::gives_drafts`]).
pub async fn forget(paths: &Paths, target: Option<&ReauthTarget>) -> bool {
    forget_with(paths, target, &SecretServiceKeyring::new()).await
}

pub async fn forget_with<K: KeyringBackend>(
    paths: &Paths,
    target: Option<&ReauthTarget>,
    _keyring: &K,
) -> bool {
    // The search index is a folder of many files, and this runs in the worker's loop,
    // which must not stop for them.
    let files = paths.clone();
    let target = target.cloned();
    on_disk(move |disk| {
        let marked = mark_ended(disk, &files, target);
        let _ = std::fs::remove_dir_all(files.search_dir());
        marked
    })
    .await
}

/// The session file, its tokens dropped and marked ended. A file that cannot be read is
/// left as it is: it may still hold the passphrase. Whether it was written.
fn mark_ended(disk: &OnDisk, paths: &Paths, target: Option<ReauthTarget>) -> bool {
    let path = paths.session_file();
    let Some(saved) = read_saved(disk, paths) else {
        return false;
    };
    let target = target.unwrap_or_else(|| saved.auth.target(&saved.homeserver));
    let ended = Saved {
        homeserver: saved.homeserver,
        passphrase: saved.passphrase,
        soft_logout: false,
        auth: SavedAuth::Ended { target },
        keyring_profile: saved.keyring_profile,
        queue_taken: Some(false),
        gives_drafts: true,
        set_aside_at: None,
    };
    let written = write_saved(disk, &path, &ended);
    if written.is_err() {
        tracing::warn!("could not mark the session ended");
    }
    written.is_ok()
}

/// Removes everything a session left behind, for an explicit logout: the session,
/// its stores, the stores set aside at earlier logins of the same account (with their
/// keyring entries) and the search index. Stores set aside of other accounts, and those
/// whose account is not known (an older build's `store.previous`, a session file that
/// cannot be read), stay with their keyring entries: their keys may exist nowhere
/// else. What the account kept in the app's storage (saved messages, kept notes) the
/// app removes when told (`MatrixEvent::LoggedOut`).
pub async fn clear(paths: &Paths, target: Option<&ReauthTarget>) {
    clear_with(paths, target, &SecretServiceKeyring::new()).await;
}

pub async fn clear_with<K: KeyringBackend>(
    paths: &Paths,
    target: Option<&ReauthTarget>,
    keyring: &K,
) {
    // As in `forget_with`: the stores are many files.
    let files = paths.clone();
    let named = target.map(|target| target.user_id.clone());
    let (mut keys, kept, current_known, unknown_stays) = on_disk(move |disk| {
        // The entry a session file names for its passphrase: none where the passphrase
        // is in the file.
        let entry = |saved: &Saved| {
            saved
                .passphrase
                .is_none()
                .then(|| saved_key(saved, &files.profile))
        };
        let saved = read_saved(disk, &files);
        let ours = saved.as_ref().map(saved_user).or(named);
        let mut keys: Vec<KeyringKey> = saved.as_ref().and_then(entry).into_iter().collect();
        for aside in ours
            .as_deref()
            .map(|user| own_set_asides(disk, &files, user))
            .unwrap_or_default()
        {
            keys.extend(read_saved(disk, &aside).as_ref().and_then(entry));
            let _ = std::fs::remove_dir_all(&aside.data_dir);
        }
        let _ = std::fs::remove_file(files.session_file());
        remove_halves(disk, &files.session_file());
        let _ = std::fs::remove_dir_all(files.store_dir());
        // What a login by QR code that was cut short left.
        let _ = std::fs::remove_dir_all(files.login_store_dir());
        let _ = std::fs::remove_file(format_file(&files));
        let _ = std::fs::remove_dir_all(files.search_dir());
        crate::storage::remove_with_siblings(&files.pending_drafts_file());
        // What the stores that stay name is theirs; one whose session file cannot be
        // read may name any entry.
        let staying: Vec<Option<Saved>> = set_aside_paths(disk, &files)
            .iter()
            .map(|aside| read_saved(disk, aside))
            .collect();
        let kept: std::collections::HashSet<KeyringKey> =
            staying.iter().flatten().filter_map(entry).collect();
        let unknown_stays = staying.iter().any(Option::is_none);
        (keys, kept, saved.is_some(), unknown_stays)
    })
    .await;
    // Once more where it is not gone: a late connection may have made its journal there again.
    if !by_code::delete(&paths.store_dir()).await {
        tracing::warn!("could not delete the store while logging out");
    }
    // Without its session file, the entry the account's session would have by its
    // name, unless a store that stays may need it.
    if let Some(target) = target
        && !current_known
        && !unknown_stays
    {
        keys.push(target.keyring_key(&paths.profile));
    }
    keys.retain(|key| !kept.contains(key));
    let mut seen = std::collections::HashSet::new();
    for key in keys {
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Err(err) = keyring.delete(&key).await {
            tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "could not delete a keyring entry while logging out"
            );
        }
    }
}

fn write_saved(disk: &OnDisk, path: &Path, saved: &Saved) -> Result<()> {
    let json = serde_json::to_vec_pretty(saved)?;
    write_private(disk, path, &json)
}

/// Writes a private file (0600) whole: a new file, on the disk before it takes the old
/// one's place, and the folder after ([`crate::storage::write_whole`]), so a crash
/// never leaves half of one, nor an old session file with a used refresh token.
///
/// What an earlier write that was cut short left of it goes first.
fn write_private(disk: &OnDisk, path: &Path, bytes: &[u8]) -> Result<()> {
    remove_halves(disk, path);
    crate::storage::write_whole(path, bytes, crate::storage::Readers::Owner)
        .with_context(|| format!("could not write {}", path.display()))
}

/// Removes what writes of the private file at `path` left when they were cut short: this
/// build's and, under its own name, an older build's. The profile is this program's alone
/// while it runs ([`crate::lock`]), so no other one is writing.
fn remove_halves(_: &OnDisk, path: &Path) {
    let _ = std::fs::remove_file(path.with_extension("json.tmp"));
    crate::storage::remove_written_halves(path);
}

/// matrix-rat's own mark of the form the profile is kept in ([`format`]).
fn format_file(paths: &Paths) -> PathBuf {
    paths.data_dir.join("format")
}

/// The profile's mark. Read with a bound: a file longer than a mark is not one.
fn read_format(_: &OnDisk, paths: &Paths) -> format::Found {
    let Ok(file) = std::fs::File::open(format_file(paths)) else {
        return format::read(None);
    };
    let mut text = String::new();
    match file.take(format::MOST as u64 + 1).read_to_string(&mut text) {
        Ok(_) => format::read(Some(&text)),
        Err(_) => format::read(None),
    }
}

/// After a good open: this build's mark, unless it is there. A newer one is only met
/// here when it speaks for nothing (a start stops at one while there is a session file
/// or a store, and offers no login), so it is written over.
fn mark_format(disk: &OnDisk, paths: &Paths) {
    if read_format(disk, paths) == (format::Found::Usable { due: false }) {
        return;
    }
    if let Err(err) = write_private(disk, &format_file(paths), format::mark().as_bytes()) {
        tracing::warn!(
            why = %crate::logsafe::kind_any(&err),
            "could not write the profile's format mark"
        );
    }
}

fn client_auth(client: &Client) -> Result<(SavedAuth, AuthSession, ReauthTarget)> {
    let homeserver = client.homeserver().to_string();
    // Not `matrix_auth().session()`: against its own documentation that one has an answer
    // for a login by the browser too, whose tokens would then be renewed the way of a
    // login with a password, which account services refuse.
    let Some(session) = client.session() else {
        bail!("no session to save");
    };
    let auth = match &session {
        AuthSession::Matrix(session) => SavedAuth::Password {
            session: session.clone(),
        },
        AuthSession::OAuth(session) => SavedAuth::Browser {
            client_id: session.client_id.as_str().to_owned(),
            session: session.user.clone(),
        },
        _ => bail!("an unknown kind of login"),
    };
    let target = auth.target(&homeserver);
    Ok((auth, session, target))
}

/// Saves refreshed access/refresh tokens during a running session without contacting
/// D-Bus. The session file is written whole, on the blocking threads. That goes on when
/// this is dropped: `turn` is held until the file is written, for those who wait for it.
pub async fn save_tokens(
    paths: &Paths,
    client: &Client,
    passphrase: &str,
    in_keyring: bool,
    keyring_profile: Option<&str>,
    turn: impl Send + 'static,
) -> Result<()> {
    let (auth, _, _) = client_auth(client)?;
    let saved = Saved {
        homeserver: client.homeserver().to_string(),
        passphrase: (!in_keyring).then(|| passphrase.to_owned()),
        soft_logout: false,
        auth,
        keyring_profile: keyring_profile.filter(|_| in_keyring).map(str::to_owned),
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    let path = paths.session_file();
    on_disk(move |disk| {
        let _turn = turn;
        #[cfg(test)]
        let _slow = slow_disk::wait(&path);
        write_saved(disk, &path, &saved)
    })
    .await
}

/// For tests: a disk that takes the tokens of one session file only when it is told to.
#[cfg(test)]
pub(super) mod slow_disk {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tokio::sync::oneshot;

    struct Held {
        path: PathBuf,
        begun: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
        done: oneshot::Sender<()>,
    }

    static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

    /// The next write of a file, as the test sees it.
    pub(in super::super) struct Slow {
        pub begun: oneshot::Receiver<()>,
        pub release: oneshot::Sender<()>,
        /// Ends when the file is written.
        pub done: oneshot::Receiver<()>,
    }

    /// Holds the next write of tokens into `path`.
    pub(in super::super) fn hold(path: &Path) -> Slow {
        let (begun_tx, begun) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        let (done_tx, done) = oneshot::channel();
        HELD.lock().unwrap().push(Held {
            path: path.to_owned(),
            begun: begun_tx,
            release: release_rx,
            done: done_tx,
        });
        Slow {
            begun,
            release,
            done,
        }
    }

    /// Waits if this write is held. What it gives is to be kept until the file is written.
    pub(super) fn wait(path: &Path) -> Option<oneshot::Sender<()>> {
        let held = {
            let mut all = HELD.lock().unwrap();
            let at = all.iter().position(|held| held.path == path)?;
            all.swap_remove(at)
        };
        let _ = held.begun.send(());
        let _ = held.release.blocking_recv();
        Some(held.done)
    }
}

/// Records a soft logout on disk: drops expired tokens while preserving the target device,
/// passphrase placement, and `<data>/store`. Written on the blocking threads.
pub async fn mark_soft_logout(paths: &Paths, active: &ActiveSession) -> Result<()> {
    let saved = Saved {
        homeserver: active.target.homeserver.clone(),
        passphrase: (!active.in_keyring).then(|| active.passphrase.clone()),
        soft_logout: true,
        auth: SavedAuth::Reauth {
            target: active.target.clone(),
        },
        keyring_profile: active.keyring_profile.clone().filter(|_| active.in_keyring),
        queue_taken: None,
        gives_drafts: true,
        set_aside_at: None,
    };
    let path = paths.session_file();
    on_disk(move |disk| write_saved(disk, &path, &saved)).await
}

/// Restores the saved session, if there is one.
#[cfg(test)]
pub async fn restore(paths: &Paths, options: &WorkerOptions) -> RestoreOutcome {
    restore_with(paths, options, &SecretServiceKeyring::new()).await
}

pub(super) async fn restore_tracked(
    paths: &Paths,
    options: &WorkerOptions,
    slot: Option<&super::ActiveClientSlot>,
) -> RestoreOutcome {
    restore_with_slot(paths, options, &SecretServiceKeyring::new(), slot).await
}

/// What a start's first look at the profile found ([`first_look`]).
enum FirstLook {
    /// A newer matrix-rat's profile: the version to use, if its mark named one.
    Newer(Option<String>),
    NoSession,
    /// The session file is there but could not be read.
    Unreadable(std::io::Error),
    /// The session file is not one.
    Damaged,
    Saved {
        saved: Box<Saved>,
        has_store: bool,
    },
}

/// A start's first look at the profile: its mark, its session file, whether it has a
/// store.
fn first_look(disk: &OnDisk, paths: &Paths) -> FirstLook {
    let path = paths.session_file();
    // A newer matrix-rat's profile: nothing of it is read, opened or changed, and no
    // login is offered (it would set its store aside for one this build made).
    if let format::Found::Newer(since) = read_format(disk, paths)
        && (path.exists() || paths.store_dir().exists())
    {
        return FirstLook::Newer(since);
    }
    if !path.exists() {
        return FirstLook::NoSession;
    }
    let json = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) => return FirstLook::Unreadable(err),
    };
    match serde_json::from_slice(&json) {
        Ok(saved) => FirstLook::Saved {
            saved: Box::new(saved),
            has_store: paths.store_dir().exists(),
        },
        Err(_) => FirstLook::Damaged,
    }
}

#[cfg(test)]
pub async fn restore_with<K: KeyringBackend>(
    paths: &Paths,
    options: &WorkerOptions,
    keyring: &K,
) -> RestoreOutcome {
    restore_with_slot(paths, options, keyring, None).await
}

async fn restore_with_slot<K: KeyringBackend>(
    paths: &Paths,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&super::ActiveClientSlot>,
) -> RestoreOutcome {
    let path = paths.session_file();
    let look = {
        let files = paths.clone();
        on_disk(move |disk| first_look(disk, &files)).await
    };
    let (saved, has_store) = match look {
        FirstLook::Newer(since) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Newer,
                format::newer_reason(since.as_deref()),
            ));
        }
        FirstLook::NoSession => return RestoreOutcome::NoSession,
        FirstLook::Unreadable(err) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unreadable,
                format!("Could not read saved session ({err}); your local store was kept intact."),
            ));
        }
        FirstLook::Damaged => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unusable,
                "The saved session file is damaged; it and your local store were kept.",
            ));
        }
        FirstLook::Saved { saved, has_store } => (*saved, has_store),
    };

    // The server ended it: the login screen, as with no session. The file stays with
    // the store until a login sets both aside.
    if matches!(saved.auth, SavedAuth::Ended { .. }) {
        return RestoreOutcome::NoSession;
    }

    // Its store was set aside once and moved back by hand: what waits in it from now on was
    // taken by nobody.
    if saved.queue_taken == Some(true) {
        let file = path.clone();
        if on_disk(move |disk| write_field(disk, &file, "queue_taken", None).is_err()).await {
            tracing::warn!("could not take the mark of a store set aside off a session");
        }
    }

    let target = saved.auth.target(&saved.homeserver);
    let key = saved_key(&saved, &paths.profile);
    let mut disk_file = DiskSessionFile(path);

    // A passphrase moved into or out of the keyring writes over or deletes its entry:
    // stores set aside that name the entry keep what it holds first. When they cannot,
    // the passphrase stays where it is this time.
    let mut mode = options.secret_store;
    if moves_passphrase(mode, keyring, &saved)
        && keep_entry_of_set_asides(
            paths,
            &key,
            mode == SecretStoreMode::File,
            keyring,
            &Saving::default(),
        )
        .await
        .is_err()
    {
        tracing::warn!("could not keep the passphrase of a store set aside: none moved now");
        mode = mode_in_place(&saved);
    }
    let resolved = match resolve_passphrase(
        mode,
        saved.passphrase.as_deref(),
        &key,
        keyring,
        &mut disk_file,
    )
    .await
    {
        Ok(ok) => ok,
        Err(err) => {
            let hold = match err {
                ResolvePassphraseError::FileStore(_) => Hold::Unreadable,
                ResolvePassphraseError::KeyringLocked(_)
                | ResolvePassphraseError::KeyringUnavailable(_)
                | ResolvePassphraseError::KeyringFailed(_)
                | ResolvePassphraseError::MissingFromKeyring => Hold::Keyring,
            };
            return RestoreOutcome::Blocked(Blocked::new(hold, err.user_message(has_store)));
        }
    };

    if !has_store {
        return RestoreOutcome::Blocked(Blocked::new(
            Hold::Unusable,
            "Saved session exists, but the local encrypted store is missing.",
        ));
    }
    // Nothing is opened over a store without its keys: the SDK would make new ones.
    let files = paths.clone();
    match on_disk(move |disk| store_has_keys(disk, &files)).await {
        Ok(true) => {}
        Ok(false) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unusable,
                "The local store has no encryption keys (its crypto database is missing or \
                 empty); it was kept as it is.",
            ));
        }
        Err(_) => {
            return RestoreOutcome::Blocked(Blocked::new(Hold::Unreadable, STORE_UNREADABLE));
        }
    }

    if saved.soft_logout || saved.auth.waits_for_a_login() {
        return RestoreOutcome::NeedReauth {
            target,
            passphrase: resolved.passphrase,
            in_keyring: resolved.in_keyring,
            // As the session file names it: the login again keeps the entry.
            keyring_profile: saved.keyring_profile,
            reason: None,
        };
    }

    let ((client, crypto), caches_set_aside) = match open_store(
        paths,
        &saved.homeserver,
        &resolved.passphrase,
        options.back_pagination,
        slot,
    )
    .await
    {
        Ok(opened) => opened,
        Err(err) if err.is::<StoreInUse>() => {
            return RestoreOutcome::Blocked(Blocked::new(Hold::Unreadable, STORE_IN_USE));
        }
        Err(err) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unreadable,
                format!("Could not open local encrypted store: {err:#}"),
            ));
        }
    };
    let session = match saved.auth {
        SavedAuth::Password { session } => AuthSession::Matrix(session),
        SavedAuth::Browser { client_id, session } => AuthSession::OAuth(Box::new(OAuthSession {
            client_id: ClientId::new(client_id),
            user: session,
        })),
        SavedAuth::Reauth { .. } | SavedAuth::Ended { .. } => unreachable!("handled above"),
    };
    if let Err(err) = client.restore_session(session).await {
        let_go(client, paths).await;
        return RestoreOutcome::Blocked(Blocked::new(
            Hold::Unreadable,
            format!("Could not restore your session: {err:#}. Your local store was kept intact."),
        ));
    }
    super::search::prune_stale_search_indexes(&client, &paths.search_dir()).await;
    let files = paths.clone();
    on_disk(move |disk| mark_format(disk, &files)).await;

    let session = ActiveSession {
        client,
        passphrase: resolved.passphrase,
        in_keyring: resolved.in_keyring,
        keyring_profile: saved.keyring_profile.filter(|_| resolved.in_keyring),
        crypto,
        target,
    };
    if caches_set_aside {
        RestoreOutcome::Running {
            session,
            notice: Some(CACHES_SET_ASIDE.to_owned()),
        }
    } else {
        RestoreOutcome::Restored(session)
    }
}

#[cfg(test)]
async fn commit_fresh_session<K: KeyringBackend>(
    paths: &Paths,
    mem_client: Client,
    options: &WorkerOptions,
    keyring: &K,
) -> Result<ActiveSession> {
    let login = Login::of(&mem_client)?;
    drop(mem_client);
    let saving = Saving::default();
    commit_fresh_session_tracked(paths, login, options, keyring, None, &saving).await
}

/// Keeps a login that was made in memory: it takes the profile over ([`Place`]) with
/// stores that start empty. Not to be dropped once `saving` has begun.
async fn commit_fresh_session_tracked<K: KeyringBackend>(
    paths: &Paths,
    login: Login,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ActiveSession> {
    let place = Place::take(paths, &login.target, None, options, keyring, saving).await?;
    place.move_in(None).await?;
    place.open(login, options, slot).await
}

/// What of a finished login is kept.
struct Login {
    homeserver: String,
    auth: SavedAuth,
    session: AuthSession,
    target: ReauthTarget,
}

impl Login {
    fn of(client: &Client) -> Result<Self> {
        let (auth, session, target) = client_auth(client)?;
        Ok(Self {
            homeserver: client.homeserver().to_string(),
            auth,
            session,
            target,
        })
    }

    /// Of a login by password that the server of `client` has answered with `made`.
    fn by_password(client: &Client, made: &login::v3::Response) -> Self {
        let homeserver = client.homeserver().to_string();
        let session = MatrixSession::from(made);
        let auth = SavedAuth::Password {
            session: session.clone(),
        };
        Self {
            target: auth.target(&homeserver),
            homeserver,
            auth,
            session: AuthSession::Matrix(session),
        }
    }
}

/// The place of a new login in the profile. Every way of logging in takes it in the same
/// three steps: [`Self::take`] keeps the passphrases, [`Self::move_in`] sets the store of
/// the session before aside, [`Self::open`] opens the new one's and writes the session
/// file. Up to the second, a login that is not kept after all gives the place back
/// ([`Self::give_back`]) and everything is as it was.
struct Place<'a, K: KeyringBackend> {
    paths: &'a Paths,
    keyring: &'a K,
    /// Of the new login's stores.
    passphrase: zeroize::Zeroizing<String>,
    /// The same where the session file is to hold it; `None`: the keyring does.
    file_passphrase: Option<String>,
    new_key: KeyringKey,
    /// The keyring entry the old session keeps its passphrase in: none where its file
    /// holds it (an entry by that name is not the old session's to change).
    old_key: Option<KeyringKey>,
    /// Where the old store goes, if there is one.
    aside: Option<PathBuf>,
    /// The old store's passphrase, where the new login takes over the entry that held it,
    /// and the entry it was carried to.
    carried: Option<(zeroize::Zeroizing<String>, KeyringKey)>,
}

impl<'a, K: KeyringBackend> Place<'a, K> {
    /// Makes the place ready for a login of `target`: the passphrase of its stores is
    /// kept, and that of the store it sets aside. `passphrase`: of stores that were made
    /// for this login already ([`by_code`]); without, a new one. An error leaves
    /// everything as it was. `saving` begins with the first change; up to there this only
    /// looks.
    async fn take(
        paths: &'a Paths,
        target: &ReauthTarget,
        passphrase: Option<zeroize::Zeroizing<String>>,
        options: &WorkerOptions,
        keyring: &'a K,
        saving: &Saving,
    ) -> Result<Self> {
        // The store of the session before is closed before anything changes ([`open_in`]):
        // the end of that session closed it ([`close`]); whatever still holds it open would
        // delete the journal of the new store made in its place.
        if !until_closed(&paths.store_dir()).await {
            bail!(STORE_STILL_OPEN);
        }

        // The new passphrase, the old session, and where its store goes (with every name
        // taken, nothing is changed), with the name of an entry of its own for a passphrase
        // carried to it.
        let (passphrase, old, aside, aside_profile) = {
            let files = paths.clone();
            on_disk(move |disk| -> Result<_> {
                let passphrase = match passphrase {
                    Some(passphrase) => passphrase,
                    None => zeroize::Zeroizing::new(generate_passphrase(disk)?),
                };
                let old = read_saved(disk, &files);
                let aside = aside_for(disk, &files)?;
                let aside_profile = aside
                    .as_deref()
                    .map(|aside| aside_keyring_profile(disk, &files.profile, aside))
                    .transpose()?;
                Ok((passphrase, old, aside, aside_profile))
            })
            .await?
        };
        let new_key = target.keyring_key(&paths.profile);
        let old_key = old
            .as_ref()
            .filter(|saved| saved.passphrase.is_none())
            .map(|saved| saved_key(saved, &paths.profile));
        // A login that keeps its passphrase in a file writes over no entry. Where a copy
        // that keeps an entry's passphrase cannot go into the keyring, a login that may keep
        // its passphrase in a file (`auto`) does so, and writes over nothing.
        let mut mode = options.secret_store;
        let mut takes_entry = login_takes_entry(mode, keyring);
        if takes_entry
            && let Err(err) =
                keep_entry_of_set_asides(paths, &new_key, false, keyring, saving).await
        {
            if mode != SecretStoreMode::Auto {
                return Err(err);
            }
            (mode, takes_entry) = (SecretStoreMode::File, false);
        }
        // The keyring entry of a store that is set aside stays: it opens that store. Only
        // when the new login's entry takes its place (the same account and device) is its
        // passphrase read first, to be kept for the set-aside store. When it cannot be read
        // the login stops here: writing over the entry would lose it.
        let carried = match &old {
            Some(saved)
                if takes_entry
                    && saved.passphrase.is_none()
                    && old_key.as_ref() == Some(&new_key)
                    // A place to go: there is a store (`aside_for`).
                    && aside.is_some() =>
            {
                keyring
                    .read(&new_key)
                    .await
                    .map_err(|err| {
                        anyhow!(
                            "could not read the passphrase of the old stores from the keyring: \
                             {err}. Nothing was changed; try again once the keyring is open."
                        )
                    })?
                    .map(zeroize::Zeroizing::new)
            }
            Some(_) | None => None,
        };
        // That passphrase is kept before the new one takes its entry, so that no step
        // leaves it in memory only: in a keyring entry of the set-aside store's own, never
        // in a file. Where that copy cannot be made, an `auto` login keeps its passphrase in
        // a file and writes over nothing; a `keyring` one stops, with nothing changed.
        let mut carried = carried.zip(
            aside_profile.map(|name| KeyringKey::new(name, &new_key.user_id, &new_key.device_id)),
        );
        saving.begins();
        if let Some((old_passphrase, key)) = &carried
            && let Err(err) = write_and_verify_keyring(keyring, key, old_passphrase).await
        {
            let _ = keyring.delete(key).await;
            if mode != SecretStoreMode::Auto {
                bail!("could not store passphrase in keyring: {err}");
            }
            (mode, carried) = (SecretStoreMode::File, None);
        }
        let mut place = Self {
            paths,
            keyring,
            passphrase,
            file_passphrase: None,
            new_key,
            old_key,
            aside,
            carried,
        };
        // Prepare the passphrase before touching any existing store so keyring failures never
        // lose or rotate `<data>/store`.
        match prepare_passphrase_for_save(mode, keyring, &place.new_key, &place.passphrase).await {
            Ok(file_passphrase) => place.file_passphrase = file_passphrase,
            Err(err) => {
                place.undo_carried().await;
                return Err(anyhow!("could not store passphrase in keyring: {err}"));
            }
        }
        Ok(place)
    }

    fn in_keyring(&self) -> bool {
        self.file_passphrase.is_none()
    }

    /// The entries go back as they were when the login is not kept: the old store's
    /// own entry gets its passphrase back, and then the copy goes. Where it cannot be
    /// written back, the copy is all there is: the old store's session file names it.
    async fn undo_carried(&self) {
        let Some((old_passphrase, key)) = &self.carried else {
            return;
        };
        if write_and_verify_keyring(self.keyring, &self.new_key, old_passphrase)
            .await
            .is_ok()
        {
            let _ = self.keyring.delete(key).await;
        } else {
            let file = self.paths.session_file();
            let place = Carried::Keyring(key.profile.clone());
            if on_disk(move |disk| keep_carried(disk, &file, &place))
                .await
                .is_err()
            {
                tracing::warn!("could not name the copy of the old stores' passphrase");
            }
        }
    }

    /// The login is not kept, and the old store is where it was: its entry gets its own
    /// passphrase back, or the new login's goes.
    async fn give_back(&self) {
        if self.carried.is_some() {
            self.undo_carried().await;
        } else {
            self.forget_new_entry().await;
        }
    }

    async fn forget_new_entry(&self) {
        if self.in_keyring() {
            let _ = self.keyring.delete(&self.new_key).await;
        }
    }

    /// Sets the old store aside, with its session file. `prepared`: the folder of stores
    /// that were made for this login ([`by_code`]), all closed, which takes the store's
    /// name then. After an error the place is given back; the old store is where it was,
    /// unless it was `prepared` that could not be moved: then it stays set aside, whole.
    async fn move_in(&self, prepared: Option<&Path>) -> Result<()> {
        // Renames, the disk's flushes, the search index's files.
        let moved = {
            let (files, aside) = (self.paths.clone(), self.aside.clone());
            let carried_place = self
                .carried
                .as_ref()
                .map(|(_, key)| Carried::Keyring(key.profile.clone()));
            on_disk(move |disk| {
                move_aside_store(disk, &files, aside.as_deref(), carried_place.as_ref())
            })
            .await
        };
        let set_aside = match moved {
            Ok(set_aside) => set_aside,
            Err(err) => {
                self.give_back().await;
                return Err(err);
            }
        };
        // An entry whose store was not set aside (there was none) opens nothing, unless a
        // store set aside names it.
        if !set_aside
            && let Some(old_key) = &self.old_key
            && *old_key != self.new_key
        {
            let (files, named) = (self.paths.clone(), old_key.clone());
            if on_disk(move |disk| set_asides_naming(disk, &files, &named).is_empty()).await {
                let _ = self.keyring.delete(old_key).await;
            }
        }
        let Some(prepared) = prepared else {
            return Ok(());
        };
        let (from, files) = (prepared.to_owned(), self.paths.clone());
        let renamed = on_disk(move |disk| {
            std::fs::rename(from, files.store_dir())?;
            sync_dir(disk, &files.data_dir);
            std::io::Result::Ok(())
        })
        .await
        .context("could not put the new stores in their place");
        if renamed.is_err() {
            self.forget_new_entry().await;
        }
        renamed
    }

    /// Opens the stores in their place and writes the session file: the login is kept.
    /// After an error its stores are closed, and its keyring entry is gone.
    async fn open(
        mut self,
        login: Login,
        options: &WorkerOptions,
        slot: Option<&super::ActiveClientSlot>,
    ) -> Result<ActiveSession> {
        let result = self.start(login, options, slot).await;
        if result.is_err() {
            self.forget_new_entry().await;
        }
        result
    }

    async fn start(
        &mut self,
        login: Login,
        options: &WorkerOptions,
        slot: Option<&super::ActiveClientSlot>,
    ) -> Result<ActiveSession> {
        let (client, crypto) = offline_client_tracked(
            self.paths,
            &login.homeserver,
            &self.passphrase,
            options.back_pagination,
            slot,
        )
        .await?;
        let started: Result<()> = async {
            client.restore_session(login.session).await?;
            let saved = Saved {
                homeserver: login.homeserver,
                passphrase: self.file_passphrase.clone(),
                soft_logout: false,
                auth: login.auth,
                keyring_profile: None,
                queue_taken: None,
                gives_drafts: false,
                set_aside_at: None,
            };
            let files = self.paths.clone();
            on_disk(move |disk| -> Result<()> {
                write_saved(disk, &files.session_file(), &saved)?;
                mark_format(disk, &files);
                Ok(())
            })
            .await
        }
        .await;
        if let Err(err) = started {
            let_go(client, self.paths).await;
            return Err(err);
        }
        Ok(ActiveSession {
            client,
            passphrase: std::mem::take(&mut *self.passphrase),
            in_keyring: self.in_keyring(),
            keyring_profile: None,
            crypto,
            target: login.target,
        })
    }
}

/// `kept_profile`: the profile part of the name of the keyring entry the session had,
/// where it is not the profile's own (a store set aside by a login of the same device
/// and moved back by hand), as the restore or the soft logout found it
/// ([`RestoreOutcome::NeedReauth`]): it is kept, so that the store goes on opening.
#[expect(
    clippy::too_many_arguments,
    reason = "preserves reauth session metadata and tracks the newly built SQLite Client"
)]
async fn commit_preserved_reauth<K: KeyringBackend>(
    paths: &Paths,
    login: Login,
    existing_passphrase: &str,
    was_in_keyring: bool,
    kept_profile: Option<&str>,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ActiveSession> {
    let Login {
        homeserver,
        auth,
        session: auth_session,
        target,
    } = login;
    let kept_profile = kept_profile.map(str::to_owned);
    let key = target.keyring_key(kept_profile.as_deref().unwrap_or(&paths.profile));
    // A passphrase moved into or out of the keyring writes over or deletes the entry:
    // stores set aside that name it keep what it holds first; when they cannot, the
    // passphrase stays where it was.
    let mut mode = options.secret_store;
    let moves = if was_in_keyring {
        mode == SecretStoreMode::File
    } else {
        login_takes_entry(mode, keyring)
    };
    if moves
        && keep_entry_of_set_asides(paths, &key, mode == SecretStoreMode::File, keyring, saving)
            .await
            .is_err()
    {
        tracing::warn!("could not keep the passphrase of a store set aside: none moved now");
        mode = if was_in_keyring {
            SecretStoreMode::Keyring
        } else {
            SecretStoreMode::File
        };
    }
    saving.begins();
    let file_passphrase = prepare_passphrase_for_save(mode, keyring, &key, existing_passphrase)
        .await
        .map_err(|err| anyhow!("could not store passphrase in keyring: {err}"))?;
    let in_keyring = file_passphrase.is_none();

    // A damaged cache is set aside here too (the login again has its own words).
    let ((client, crypto), _) = open_store(
        paths,
        &homeserver,
        existing_passphrase,
        options.back_pagination,
        slot,
    )
    .await?;
    let started: Result<()> = async {
        client.restore_session(auth_session).await?;
        super::search::prune_stale_search_indexes(&client, &paths.search_dir()).await;
        let saved = Saved {
            homeserver,
            passphrase: file_passphrase,
            soft_logout: false,
            auth,
            keyring_profile: kept_profile.clone().filter(|_| in_keyring),
            queue_taken: None,
            gives_drafts: false,
            set_aside_at: None,
        };
        let files = paths.clone();
        on_disk(move |disk| -> Result<()> {
            write_saved(disk, &files.session_file(), &saved)?;
            mark_format(disk, &files);
            Ok(())
        })
        .await
    }
    .await;
    if let Err(err) = started {
        let_go(client, paths).await;
        return Err(err);
    }

    if was_in_keyring && !in_keyring {
        let _ = keyring.delete(&key).await;
    }

    Ok(ActiveSession {
        client,
        passphrase: existing_passphrase.to_owned(),
        in_keyring,
        keyring_profile: kept_profile.filter(|_| in_keyring),
        crypto,
        target,
    })
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "what a login again keeps of the session it renews, one value each"
)]
async fn finish_reauth<K: KeyringBackend>(
    paths: &Paths,
    mem_client: Client,
    expected: &ReauthTarget,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    keyring: &K,
) -> Result<ReauthOutcome> {
    finish_reauth_tracked(
        paths,
        Login::of(&mem_client)?,
        expected,
        existing_passphrase,
        was_in_keyring,
        keyring_profile,
        options,
        keyring,
        None,
        &Saving::default(),
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "what a login again keeps of the session it renews, one value each"
)]
async fn finish_reauth_tracked<K: KeyringBackend>(
    paths: &Paths,
    login: Login,
    expected: &ReauthTarget,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ReauthOutcome> {
    let actual = &login.target;
    // A store without its keys is not kept: it is set aside as it is. One that cannot
    // be looked into just now decides nothing. For another account nobody looks.
    let has_keys = if same_account(&expected.user_id, &actual.user_id) {
        let files = paths.clone();
        on_disk(move |disk| store_has_keys(disk, &files))
            .await
            .map_err(|_| anyhow!(STORE_UNREADABLE))?
    } else {
        false
    };
    match verify_reauth_identity(
        &expected.user_id,
        &expected.device_id,
        Some(&actual.user_id),
        Some(&actual.device_id),
        has_keys,
    ) {
        ReauthDecision::OtherAccount => {
            tracing::warn!("logged in again as another account: not kept");
            bail!(other_account(&expected.user_id, &actual.user_id))
        }
        ReauthDecision::KeepStore => {
            let session = commit_preserved_reauth(
                paths,
                login,
                existing_passphrase,
                was_in_keyring,
                keyring_profile,
                options,
                keyring,
                slot,
                saving,
            )
            .await?;
            Ok(ReauthOutcome {
                session,
                kept_device: true,
            })
        }
        ReauthDecision::ReplaceStore { reason } => {
            tracing::warn!(%reason, "re-authentication cannot reuse the existing store; starting fresh");
            let session =
                commit_fresh_session_tracked(paths, login, options, keyring, slot, saving).await?;
            Ok(ReauthOutcome {
                session,
                kept_device: false,
            })
        }
    }
}

#[cfg(test)]
pub async fn login_password(
    paths: &Paths,
    homeserver: &str,
    username: &str,
    password: &str,
    options: &WorkerOptions,
) -> Result<ActiveSession> {
    let saving = Saving::default();
    login_password_tracked(
        paths, homeserver, username, password, options, None, &saving,
    )
    .await
}

pub(super) async fn login_password_tracked(
    paths: &Paths,
    homeserver: &str,
    username: &str,
    password: &str,
    options: &WorkerOptions,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ActiveSession> {
    if homeserver.trim().is_empty() || username.trim().is_empty() || password.is_empty() {
        bail!("homeserver, username and password are all needed");
    }
    let at = LoginAt::Typed(homeserver.trim());
    let client = discover_memory_client(at).await?;
    let request = password_login(username.trim(), password, None, DEVICE_NAME);
    let made = saving
        .ask(&client, None, request)
        .await
        .map_err(|err| at.failed(&err, format!("login was refused: {err}")))?;
    commit_fresh_session_tracked(
        paths,
        Login::by_password(&client, &made),
        options,
        &SecretServiceKeyring::new(),
        slot,
        saving,
    )
    .await
}

#[cfg(test)]
pub async fn reauth_password(
    paths: &Paths,
    target: &ReauthTarget,
    password: &str,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
) -> Result<ReauthOutcome> {
    reauth_password_tracked(
        paths,
        target,
        password,
        existing_passphrase,
        was_in_keyring,
        keyring_profile,
        options,
        None,
        &Saving::default(),
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "reauth helper passes session renewal metadata explicitly"
)]
pub(super) async fn reauth_password_tracked(
    paths: &Paths,
    target: &ReauthTarget,
    password: &str,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ReauthOutcome> {
    if password.is_empty() {
        bail!("a password is needed");
    }
    let at = LoginAt::Again(&target.homeserver);
    let client = discover_memory_client(at).await?;
    let renewed = (target.user_id.as_str(), target.device_id.as_str());
    let request = password_login(renewed.0, password, Some(renewed.1), DEVICE_NAME);
    let made = saving
        .ask(&client, Some(renewed), request)
        .await
        .map_err(|err| at.failed(&err, format!("login was refused: {err}")))?;
    finish_reauth_tracked(
        paths,
        Login::by_password(&client, &made),
        target,
        existing_passphrase,
        was_in_keyring,
        keyring_profile,
        options,
        &SecretServiceKeyring::new(),
        slot,
        saving,
    )
    .await
}

/// What an account service is told of this app, which logs in by `grants`.
fn app_metadata(grants: Vec<OAuthGrantType>) -> Result<Raw<ClientMetadata>> {
    let mut metadata = ClientMetadata::new(
        ApplicationType::Native,
        grants,
        Localized::new(Url::parse(CLIENT_URI)?, []),
    );
    metadata.client_name = Some(Localized::new(DEVICE_NAME.to_owned(), []));
    Ok(Raw::new(&metadata)?)
}

/// [`app_metadata`] of a login by the browser, which comes back to `redirect_uri`.
fn browser_metadata(redirect_uri: &Url) -> Result<Raw<ClientMetadata>> {
    app_metadata(vec![OAuthGrantType::AuthorizationCode {
        redirect_uris: vec![super::auth::registered_loopback(redirect_uri)],
    }])
}

/// Said when the server names a page to log in on that is not opened.
const BAD_LOGIN_PAGE: &str = "the login page this homeserver names is not a web address \
     that is safe to open, so it was not opened";

/// Said on the form of a login again whose tokens are of another device than the one its
/// store was made for.
const OTHER_DEVICE: &str = "Server issued a new device ID: the local store here is not for \
     that device, so it was left as it is";
/// The same where the server does not say which device they are of.
const NOT_CONFIRMED: &str = "the homeserver did not confirm the new login; try again here";
/// Said of a first login whose tokens are of another device than the one it asked for, which
/// is the one the keys here are made for.
const NOT_THE_DEVICE: &str = "the homeserver logged you in as another device than the one \
     asked for, and encrypted messages would not work with that";

/// The device `whoami` names for the tokens of a login, once it is asked. The SDK does not
/// compare it: it takes the device it asked for as the one it got.
type Named = Arc<OnceLock<String>>;

/// How long a first login waits for that, and it goes on without: the server has just said
/// who logged in, so what it leaves unanswered now is far more likely a hitch of its own or
/// of the network than another device, and no reason to have the user approve it all again.
const NAMED_MOST: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(10)
};

/// The login of `client` at `at`, up to its tokens. The page to approve it on is told to
/// the app, which opens it, only if it is one to open ([`super::grant::approval_address`]).
/// A login again, for `reauth`, ends well only with tokens of that very device (or of
/// another account, which [`finish_reauth_tracked`] refuses); a first one with any but those
/// of a device that the server says is another than the one asked for.
async fn run_oauth_login(
    client: &Client,
    at: LoginAt<'_>,
    events: &UnboundedSender<MatrixEvent>,
    reauth: Option<&ReauthTarget>,
    saving: &Saving,
) -> Result<()> {
    client.oauth().server_metadata().await.map_err(|err| {
        let not_offered = "this homeserver does not offer browser login; use a password";
        at.failed(&err, not_offered.to_owned())
    })?;

    let (redirect_uri, redirect) = LocalServerBuilder::new()
        .spawn()
        .await
        .context("could not start the local redirect server")?;
    let registration = ClientRegistrationData::new(browser_metadata(&redirect_uri)?);

    let oauth = client.oauth();
    if let Some(target) = reauth
        && let Some(client_id) = &target.client_id
    {
        oauth.restore_registered_client(ClientId::new(client_id.clone()));
    }
    let device_id = reauth.map(|target| OwnedDeviceId::from(target.device_id.as_str()));
    let mut builder = oauth.login(redirect_uri, device_id, Some(registration), None);
    if let Some(target) = reauth
        && let Ok(uid) = UserId::parse(&target.user_id)
    {
        builder = builder.user_id_hint(&uid);
    }
    let authorization = builder
        .build()
        .await
        .map_err(|err| at.failed(&err, format!("could not start browser login: {err}")))?;
    // A homeserver on plain http may have its login page there as well.
    let plain_http = client.homeserver().scheme() == "http";
    let page = super::grant::approval_address(&authorization.url, plain_http)
        .ok_or_else(|| anyhow!(BAD_LOGIN_PAGE))?;
    let _ = events.send(MatrixEvent::BrowserLoginUrl(page));

    let query = redirect.await;
    let query = query.ok_or_else(|| anyhow!("the browser did not complete the login"))?;
    let named = Named::default();
    let finishing = {
        let (client, named, again) = (client.clone(), named.clone(), reauth.is_some());
        async move {
            oauth.finish_login(query.into()).await?;
            let device = if again {
                client.whoami().await?.device_id
            } else {
                device_of_a_first_login(&client, NAMED_MOST).await
            };
            if let Some(device) = device {
                let _ = named.set(device.to_string());
            }
            Ok(())
        }
    };
    let renewed = reauth.map(|target| (target.user_id.clone(), target.device_id.clone()));
    let undo = undo_browser_login(client.clone(), renewed, named.clone());
    saving
        .see(finishing, undo)
        .await
        .map_err(|err| at.failed(&err, format!("login was refused: {err}")))?;
    let Some(target) = reauth else {
        if got_another_device(client, named.get().map(String::as_str)) {
            bail!(NOT_THE_DEVICE)
        }
        return Ok(());
    };
    let of_the_account = client
        .user_id()
        .is_some_and(|user| same_account(&target.user_id, user.as_str()));
    match named.get() {
        _ if !of_the_account => Ok(()),
        Some(device) if *device == target.device_id => Ok(()),
        Some(_) => {
            tracing::warn!("logged in again as another device: not kept");
            bail!(OTHER_DEVICE)
        }
        None => {
            tracing::warn!("the server names no device for a login again: not kept");
            bail!(NOT_CONFIRMED)
        }
    }
}

/// The device the server names for the tokens of a first login; `None` where it names none
/// or does not answer within `most` ([`NAMED_MOST`]).
async fn device_of_a_first_login(client: &Client, most: Duration) -> Option<OwnedDeviceId> {
    let why = match crate::rt::timeout(most, client.whoami()).await {
        Ok(Ok(who)) => return who.device_id,
        Ok(Err(err)) => crate::logsafe::kind(&err),
        Err(_) => crate::logsafe::TIMED_OUT,
    };
    tracing::warn!(%why, "the server does not say which device a first login is of: kept");
    None
}

/// Whether the device the server `named` for the first login of `client` is another than
/// the one it asked for, which is the one its keys are made for. Only the server's word
/// counts: where it names none, the login is taken for the one asked for.
fn got_another_device(client: &Client, named: Option<&str>) -> bool {
    let asked = client.device_id().map(|device| device.as_str());
    let another = named.is_some() && asked.is_some() && named != asked;
    if another {
        tracing::warn!("a first login got another device than it asked for: not kept");
    }
    another
}

/// How long the logout of a login by the browser waits for what the SDK asks the server on
/// its own right after it: well within what an app that closes has for the logout
/// ([`super::saving::LOGOUT_CLOSING`]).
const LOOKS_MOST: Duration = Duration::from_millis(500);

/// Logs the login by the browser of `client` out again: what became of it, `None`
/// where there is none to log out. `renewed` is the user and the device of a login again:
/// that device stays, as with a password ([`Saving::ask`]); so does one whose user the
/// server did not get to say, for it was asked to be that device. `named`: which device it
/// is by the server's word; without, it is taken for the one asked for.
async fn undo_browser_login(
    client: Client,
    renewed: Option<(String, String)>,
    named: Named,
) -> Option<NotKept> {
    let session = session_of(&client);
    let stays = match (&renewed, &session) {
        (Some((of, old)), Some((user, asked))) => {
            renews((of, old), (user, named.get().unwrap_or(asked)))
        }
        (Some(_), None) => true,
        (None, _) => false,
    };
    if stays {
        return None;
    }
    // Logged in, the SDK looks after the account's encryption, in a task that nothing ends:
    // it is let finish, or what it asks for comes after the login's end.
    let looks = client.encryption();
    let _ = crate::rt::timeout(LOOKS_MOST, looks.wait_for_e2ee_initialization_tasks()).await;
    let left = by_code::end_browser_login(&client, LOGOUT_MOST).await?;
    Some(NotKept {
        left,
        account: session.map(|(user, _)| user),
    })
}

/// OAuth 2.0 login: the user approves in a browser, which then redirects to a
/// temporary web server on this machine. Dropping the future cancels the login and
/// closes that server.
pub(super) async fn login_browser_tracked(
    paths: &Paths,
    homeserver: &str,
    events: &UnboundedSender<MatrixEvent>,
    options: &WorkerOptions,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ActiveSession> {
    if homeserver.trim().is_empty() {
        bail!("a homeserver is needed");
    }
    let at = LoginAt::Typed(homeserver.trim());
    let client = discover_memory_client(at).await?;
    run_oauth_login(&client, at, events, None, saving).await?;
    commit_fresh_session_tracked(
        paths,
        Login::of(&client)?,
        options,
        &SecretServiceKeyring::new(),
        slot,
        saving,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "reauth helper passes session renewal metadata explicitly"
)]
pub(super) async fn reauth_browser_tracked(
    paths: &Paths,
    target: &ReauthTarget,
    events: &UnboundedSender<MatrixEvent>,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    slot: Option<&super::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ReauthOutcome> {
    let at = LoginAt::Again(&target.homeserver);
    let client = discover_memory_client(at).await?;
    run_oauth_login(&client, at, events, Some(target), saving).await?;
    finish_reauth_tracked(
        paths,
        Login::of(&client)?,
        target,
        existing_passphrase,
        was_in_keyring,
        keyring_profile,
        options,
        &SecretServiceKeyring::new(),
        slot,
        saving,
    )
    .await
}

#[cfg(test)]
mod tests {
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
        let RestoreOutcome::NeedReauth { target, .. } =
            restore_with(&paths, &options, &keyring).await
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

        async fn read(
            &self,
            key: &KeyringKey,
        ) -> std::result::Result<Option<String>, KeyringError> {
            if self.unavailable || self.fail_reads {
                return Err(KeyringError::Unavailable("bus unavailable".into()));
            }
            if self.locked {
                return Err(KeyringError::Locked("keyring locked".into()));
            }
            Ok(self.entries.lock().unwrap().get(key).cloned())
        }

        async fn write(
            &self,
            key: &KeyringKey,
            secret: &str,
        ) -> std::result::Result<(), KeyringError> {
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
            if set_aside
                || self.garble_profile.lock().unwrap().as_deref() == Some(key.profile.as_str())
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
        let ended = tokio::task::block_in_place(|| {
            std::thread::scope(|threads| threads.spawn(start).join())
        });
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
                let active =
                    commit_fresh_session(&paths, logged_in(device).await, &options, &keyring)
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
            let first =
                commit_fresh_session(&paths, logged_in("DEV1").await, &in_keyring, &keyring)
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
        let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await
        else {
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
        let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await
        else {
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
        let RestoreOutcome::Running { session, .. } =
            restore_with(&paths, &options, &keyring).await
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
        let err =
            commit_fresh_session_tracked(&paths, login, &options, &keyring, Some(&slot), &saving)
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
        let mode =
            move |mode| std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(mode));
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
}
