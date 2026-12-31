//! The browser's session (docs/developers/WEB-PHASE-2.md §2, "Stores, session and login"), with
//! the calls the native `session` has: the stores in IndexedDB under a prefix of their
//! own per login (`mr-…`), encrypted with a random passphrase kept in `localStorage`
//! (`mr.passphrase`); the session in the record `mr.session` ([`super::record`]); a
//! login by password as in the terminal, or by the browser with OAuth by redirect
//! ([`super::oauth`]).
//!
//! What goes to the console names kinds only ([`page::log_kind`] takes fixed words);
//! the errors and notes for the login screen name no account, device, address, token,
//! code or state either.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::config::StoreConfig;
use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata;
use matrix_sdk::ruma::api::client::session::login;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId};
use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
use matrix_sdk_base::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_indexeddb::IndexeddbStores;
use tokio::sync::mpsc::UnboundedSender;
use url::Url;
use zeroize::Zeroizing;

use super::format;
use super::kv::{Kv, PageStorage, Unreadable};
use super::leftovers::{self, LogoutDecision, LogoutPlan};
use super::oauth::{
    self, AfterInvalidClient, Answer, Pending, Refusal, Registration, Return, Unusable,
};
use super::old_logins;
use super::page;
use super::record::{self, Login, NotSetAside, Record, Relogin, Saved, Tokens};
pub use super::{
    ActiveSession, Blocked, Hold, ReauthKind, ReauthOutcome, ReauthTarget, RestoreOutcome,
};
use crate::logsafe::Why;
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::media_store::LeanMediaStore;
use crate::matrix::reason::explain;
use crate::matrix::saving::{NotKept, Saving, password_login};
use crate::matrix::{Left, MatrixCmd, MatrixEvent, WorkerOptions};
use crate::paths::Paths;

/// The device's name in the account's sessions.
const DEVICE_NAME: &str = "matrix-rat web";
/// What the account service shows of the app.
const CLIENT_NAME: &str = "matrix-rat";
/// A native client's `client_uri` (on http://localhost): account services want https.
const CLIENT_URI: &str = "https://github.com/tylerstyle/matrix-rat";

const NO_STORAGE: &str = "This browser keeps nothing for this page (its storage is off, or \
     this is a private window), so a login could not be kept.";
const NO_REDIRECT: &str = "A login by the browser needs this page on https (or on \
     localhost); log in with a password here.";
const OTHER_VERSION: &str = "The saved session here was written by a newer matrix-rat; it \
     was kept.";
const DAMAGED: &str = "The saved session could not be read; it was kept.";
const NO_PASSPHRASE: &str = "The key of the local stores is missing; the stores were kept.";
/// The browser would not let the stores' passphrase be read just now.
const PASSPHRASE_UNREAD: &str = "The key of the local stores could not be read just now; \
     the stores were kept.";
const NO_STORES: &str = "Could not open the local stores just now; they were kept.";
/// The stores' databases are of a newer version than this build's (the browser's
/// `VersionError`): a newer matrix-rat wrote them.
const NEWER_STORES: &str = "The local stores here were written by a newer matrix-rat; they \
     were kept.";
const NOT_RESTORED: &str = "Could not restore your session. Log in again.";
/// At start, the session was kept: trying again may be all it takes.
const NOT_RESTORED_KEPT: &str = "Could not restore your session just now; it was kept.";
/// Every place for a session set aside is taken (`record::PREVIOUS_MOST`).
const PREVIOUS_FULL: &str = "This browser keeps the stores of 20 earlier sessions already, \
     and this login would set aside one more. Clearing this site's data in the browser's \
     settings deletes them (and their keys); then log in again.";
const NOT_REACHED: &str = "The account service could not be reached; try again here.";
const NOT_READ: &str = "The account service's answer could not be read; try again here.";
/// Said by the login screen when a browser login went to the account service and the
/// page never got its answer (Back, an unknown client id, a closed tab).
const LOGIN_NOT_BACK: &str = "The browser login did not come back to this page; try again.";
const FRESH_STORE: &str = "Server issued a new device ID; started a fresh local store.";
const STORES_GONE: &str = "The local stores of the saved session are gone; log in again to \
     start new ones.";
/// This browser cannot list its databases, and did not say whether the stores are there.
const STORES_NOT_CHECKED: &str = "Could not check the local stores just now; they were \
     kept. Try again in a moment.";
/// On the re-authenticate form, whose "Log out" is the way on.
const STORES_GONE_REAUTH: &str = "The local stores of this session are gone, so its device \
     cannot be used here again: log out, then log in.";
/// After a login again by the browser: the session was forgotten here, and its tokens
/// given back.
const STORES_GONE_RELOGIN: &str = "The local stores of this session are gone; log in again.";
const NOT_THIS_SESSIONS: &str = "The saved session here is another one, or could not be read.";
const NO_WHOAMI: &str = "Could not reach the homeserver; try again here.";
const WHOAMI_REFUSED: &str = "The homeserver refused the new login; try again here.";
const NOT_CONFIRMED: &str = "The homeserver did not confirm the new login; try again here.";

/// How long a request of the login's own (the token request, `whoami`, giving tokens
/// back) may take.
const WAIT: Duration = Duration::from_secs(30);
/// Total time budget for best-effort logout of the phase 1 test build's device at first
/// start: short so an unreachable old homeserver never stalls startup.
const LEFTOVER_LOGOUT_TIMEOUT: Duration = Duration::from_secs(6);

/// Process-wide write fence for single-tab browser sessions (`H1` / `M1`): once armed
/// (on Page Lifecycle `freeze`, takeover after freeze, or a fatal JS trap before releasing
/// `mr.worker`), this page never writes to `mr.session` or `mr.passphrase` again until
/// explicitly disarmed after cleanly re-acquiring `mr.worker` on `resume`.
static BROWSER_WRITE_FENCED: AtomicBool = AtomicBool::new(false);

/// Arms or disarms the browser session write fence (`H1` / `M1`).
pub fn set_browser_write_fenced(fenced: bool) {
    BROWSER_WRITE_FENCED.store(fenced, Ordering::SeqCst);
}

/// Whether this page is currently fenced from writing `mr.session` or `mr.passphrase`.
pub fn is_browser_write_fenced() -> bool {
    BROWSER_WRITE_FENCED.load(Ordering::SeqCst)
}

/// Permanent process-wide panic-abandon latch for the browser runtime: once tripped by
/// the panic hook, every running worker wakes immediately, stops sync and the send queue,
/// skips store and network writes, exits as abandoned, and notifies JS to release locks.
static BROWSER_PANIC_ABANDON: AtomicBool = AtomicBool::new(false);
static BROWSER_PANIC_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

/// Arms the permanent browser panic fence and wakes any running worker to abandon.
pub fn abandon_browser_on_panic() {
    BROWSER_WRITE_FENCED.store(true, Ordering::SeqCst);
    BROWSER_PANIC_ABANDON.store(true, Ordering::SeqCst);
    BROWSER_PANIC_NOTIFY.notify_waiters();
}

/// Whether the browser panic hook has permanently abandoned this page's worker.
pub fn is_browser_panic_abandoned() -> bool {
    BROWSER_PANIC_ABANDON.load(Ordering::SeqCst)
}

pub(crate) use page::notify_crash_worker_stopped;

/// Resolves once [`abandon_browser_on_panic`] has been called (immediately if already set).
pub(crate) async fn wait_browser_panic_abandon() {
    loop {
        let notified = BROWSER_PANIC_NOTIFY.notified();
        if BROWSER_PANIC_ABANDON.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }
}

thread_local! {
    /// The account service's answer (the page's query), from the shell, for the next
    /// restore only.
    static ANSWER: RefCell<Option<Zeroizing<String>>> = const { RefCell::new(None) };
    /// A login by the browser to start again at once: the token endpoint no longer knew
    /// its client id (`invalid_client`). Taken by the worker ([`take_back`]).
    static RESTART: RefCell<Option<Restart>> = const { RefCell::new(None) };
    /// The next login by the browser is that start again: it is not started again a
    /// second time (`Pending::again`).
    static AGAIN: Cell<bool> = const { Cell::new(false) };
    /// The homeserver as typed for a login by the browser that came back without a
    /// session, for the login screen to show again. Taken by the worker ([`take_back`]).
    static TYPED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// A login by the browser to start again: at this homeserver, or a login again of the
/// saved session.
struct Restart {
    homeserver: String,
    reauth: bool,
}

/// The browser's: what the login screen gets back at a page start or after logout: the
/// homeserver typed for a login by the browser that came back without a session (or,
/// failing that, the last homeserver that logged in successfully from `mr.homeserver`,
/// for a fresh login screen where `reauth` is false), and the login that starts again by
/// itself after `invalid_client` (once), as the command the user would give:
/// `LoginBrowser` on the login screen, `ReauthBrowser` when asked to log in again.
pub fn take_back(reauth: bool) -> (Option<String>, Option<MatrixCmd>) {
    let typed = TYPED
        .with(|typed| typed.borrow_mut().take())
        .filter(|_| !reauth);
    let homeserver = if reauth {
        None
    } else {
        typed.or_else(|| PageStorage::local().and_then(|local| record::last_homeserver(&local)))
    };
    let restart = RESTART
        .with(|restart| restart.borrow_mut().take())
        .filter(|restart| restart.reauth == reauth);
    let command = restart.map(|restart| {
        AGAIN.with(|again| again.set(true));
        page::log_kind("the login by the browser starts again with a new registration");
        if reauth {
            MatrixCmd::ReauthBrowser
        } else {
            MatrixCmd::LoginBrowser {
                homeserver: restart.homeserver,
            }
        }
    });
    (homeserver, command)
}

/// What a page start left for the login screen goes: a start that has a session (or a
/// new start) never starts a login by itself, and shows no homeserver of an earlier one.
fn forget_back() {
    RESTART.with(|restart| restart.borrow_mut().take());
    AGAIN.with(|again| again.set(false));
    TYPED.with(|typed| typed.borrow_mut().take());
}

/// A login by the browser that did not finish: the homeserver typed for it (a new
/// login's, not a login again's) goes back on the login screen.
fn keep_typed(reauth: bool, homeserver: Option<String>) {
    if !reauth {
        TYPED.with(|typed| *typed.borrow_mut() = homeserver);
    }
}

/// The browser's: `note` (one of the fixed notes of a logout) for the login screen of
/// the page's next start, which comes with a reload: kept in this tab's
/// `sessionStorage` under a code, never as text.
pub fn keep_note(note: &str) {
    if let Some(session) = PageStorage::session() {
        record::keep_note_in(&session, note);
    }
}

/// The note the page's previous start kept ([`keep_note`]), once.
fn take_note() -> Option<&'static str> {
    let session = PageStorage::session()?;
    record::take_note_from(&session)
}

/// The shell hands over the page's query when it holds an account service's answer
/// ([`is_oauth_answer`]), before the worker starts, and cleans the address bar.
pub fn hand_over_oauth_answer(search: String) {
    ANSWER.with(|answer| *answer.borrow_mut() = Some(Zeroizing::new(search)));
}

/// Whether the page's query (`location.search`) is an account service's answer.
pub fn is_oauth_answer(search: &str) -> bool {
    oauth::is_answer(search)
}

/// Whether a login by the browser can be offered on this page: on https, or on http
/// at a loopback address; not on plain http elsewhere.
pub fn browser_login_offered() -> bool {
    page::here()
        .is_some_and(|here| oauth::registration_kind(&here.protocol, &here.hostname).is_some())
}

fn take_answer() -> Option<Zeroizing<String>> {
    ANSWER.with(|answer| answer.borrow_mut().take())
}

fn local() -> Result<PageStorage> {
    PageStorage::local().ok_or_else(|| anyhow!(NO_STORAGE))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    page::random().ok_or_else(|| anyhow!("The browser gave no random numbers."))
}

/// Two things to say, in order.
fn join(first: Option<String>, then: &str) -> String {
    match first {
        Some(first) => format!("{first} {then}"),
        None => then.to_owned(),
    }
}

/// A start that could not open the saved session: `hold` says why, `note` (what came
/// before) and `then` what the login screen says.
fn blocked(hold: Hold, note: Option<String>, then: &str) -> RestoreOutcome {
    RestoreOutcome::Blocked(Blocked::new(hold, join(note, then)))
}

/// Where the tokens of a login that is not kept are given back.
#[derive(Clone)]
enum GiveBack {
    /// A login by password's: `/logout` at the homeserver (its device goes with it).
    Logout { homeserver: String },
    /// A login by the browser's: the account service's revocation endpoint (RFC 7009),
    /// for its client.
    Revoke { endpoint: String, client_id: String },
}

/// The tokens of a login that is not kept (its stores could not be made or kept, or
/// the homeserver did not confirm it), to give back: otherwise its device would stay
/// listed on the account, with tokens nobody holds.
struct Unkept {
    /// The account, if the homeserver said so.
    user: Option<String>,
    to: GiveBack,
    access: Zeroizing<String>,
    refresh: Option<Zeroizing<String>>,
}

impl Unkept {
    fn new(user: Option<&str>, to: GiveBack, access: &str, refresh: Option<&str>) -> Self {
        Self {
            user: user.map(str::to_owned),
            to,
            access: Zeroizing::new(access.to_owned()),
            refresh: refresh.map(|refresh| Zeroizing::new(refresh.to_owned())),
        }
    }

    /// Best effort, and said in the console by its kind only; `saving` has the words for
    /// the user.
    async fn give_back(self, saving: &Saving) {
        let not_kept = |left| NotKept {
            left,
            account: self.user.clone(),
        };
        // Nobody stops this, nor does it once more.
        saving.given_back(not_kept(Left::Device));
        let http = matrix_sdk::reqwest::Client::new();
        let given = match &self.to {
            GiveBack::Logout { homeserver } => {
                match Url::parse(homeserver).ok().filter(oauth::https_or_loopback) {
                    Some(homeserver) => {
                        let logout = format!(
                            "{}/_matrix/client/v3/logout",
                            homeserver.as_str().trim_end_matches('/')
                        );
                        let bearer = Zeroizing::new(format!("Bearer {}", self.access.as_str()));
                        http.post(logout)
                            .header("Authorization", bearer.as_str())
                            .header("Content-Type", "application/json")
                            .body("{}")
                            .timeout(WAIT)
                            .send()
                            .await
                            .is_ok_and(|response| response.status().is_success())
                    }
                    None => false,
                }
            }
            GiveBack::Revoke {
                endpoint,
                client_id,
            } => match Url::parse(endpoint).ok().filter(oauth::require_https) {
                Some(endpoint) => {
                    let refresh = self.refresh.as_deref().map(String::as_str);
                    let (token, hint) = oauth::ends_login(&self.access, refresh);
                    let body = oauth::revocation_request(token, hint, client_id);
                    http.post(endpoint)
                        .header("Content-Type", "application/x-www-form-urlencoded")
                        .body(body.to_string())
                        .timeout(WAIT)
                        .send()
                        .await
                        .is_ok_and(|response| response.status().is_success())
                }
                None => false,
            },
        };
        page::log_kind(if given {
            saving.given_back(not_kept(Left::Nothing));
            "the tokens of a login not kept were given back"
        } else {
            "the tokens of a login not kept could not be given back"
        });
    }
}

/// As natively: cross-signing and backups are never set up behind the user's back.
fn encryption_settings() -> EncryptionSettings {
    EncryptionSettings {
        auto_enable_cross_signing: false,
        backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        auto_enable_backups: false,
    }
}

/// For logging in before any store is made: failed attempts and logins again of
/// another device never touch the stores.
async fn memory_client(homeserver: &str) -> Result<Client> {
    if let Some(msg) = super::homeserver_syntax_error(homeserver) {
        page::log_kind("the homeserver address is not valid");
        bail!("{msg}");
    }
    Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .with_encryption_settings(encryption_settings())
        .with_threading_support(crate::matrix::threads::SUPPORT)
        .handle_refresh_tokens()
        .build()
        .await
        .map_err(|_| {
            page::log_kind("the homeserver could not be found");
            anyhow!("Could not find or reach that homeserver.")
        })
}

/// Whether opening the stores failed because one of them was written by a newer
/// matrix-rat. By the SDK's error types where it has them: the crypto store's own
/// check of its version, and the browser's `VersionError` (a database of a higher
/// version than this build opens it at) as the state, crypto, event cache and media
/// stores pass it on. The event cache and media stores' errors of a transaction are of
/// a type the SDK does not export: there the name is looked for in the error's text
/// ([`record::written_by_newer`]). The browser suite opens each of the four newer.
fn stores_newer(err: &matrix_sdk_indexeddb::OpenStoreError) -> bool {
    use matrix_sdk_indexeddb::{
        IndexeddbCryptoStoreError as Crypto, IndexeddbEventCacheStoreError as EventCache,
        IndexeddbMediaStoreError as Media, IndexeddbStateStoreError as State,
        OpenStoreError as Open,
    };
    let newer = |name: &str| name == record::VERSION_ERROR;
    let typed = match err {
        Open::State(matrix_sdk_base::StoreError::Backend(inner)) => matches!(
            inner.downcast_ref::<State>(),
            Some(State::DomException { name, .. }) if newer(name)
        ),
        Open::Crypto(Crypto::SchemaTooNewError { .. }) => true,
        Open::Crypto(Crypto::DomException { name, .. })
        | Open::Event(EventCache::DomException { name, .. })
        | Open::Media(Media::DomException { name, .. }) => newer(name),
        Open::State(_)
        | Open::Crypto(_)
        | Open::FailedToLoadStoreCipher
        | Open::Event(_)
        | Open::Media(_) => false,
    };
    typed || record::written_by_newer(err)
}

/// A client on a login's stores, at the known address (no request: a saved session
/// starts offline too). The stores are the SDK's IndexedDB stores, encrypted with the
/// passphrase, as `ClientBuilder::indexeddb_store` opens them; only its media store has
/// ours in front of it, which keeps large files out of it (`matrix::media_store`). With
/// the client comes a weak way to its crypto store ([`CryptoHandle`]).
async fn store_client(
    homeserver: &str,
    store: &str,
    passphrase: &str,
    back_pagination: bool,
) -> Result<(Client, CryptoHandle), StoresNotOpen> {
    page::hold_idb_shared_lock().await;
    let stores = IndexeddbStores::open(store, Some(passphrase))
        .await
        .map_err(|err| {
            if stores_newer(&err) {
                page::log_kind("the local stores are of a newer version");
                StoresNotOpen::Newer
            } else {
                page::log_kind("the local stores could not be opened");
                StoresNotOpen::Unreadable
            }
        })?;
    // One page holds the stores, as one process does natively: the lease of the SDK's
    // lock between processes would be written to IndexedDB 20 times a second. (One page
    // per origin: the Web Locks of web/src/lock.rs.)
    let (crypto, handle) = CryptoHandle::share(stores.crypto);
    let config = StoreConfig::new(CrossProcessLockConfig::SingleProcess)
        .state_store(stores.state)
        .crypto_store(crypto)
        .event_cache_store(stores.event_cache)
        .media_store(LeanMediaStore::new(stores.media));
    let builder = Client::builder()
        .homeserver_url(homeserver)
        .with_encryption_settings(encryption_settings())
        .with_enable_automatic_back_pagination(back_pagination)
        .handle_refresh_tokens();
    handle.build(builder, config).await.map_err(|_| {
        page::log_kind("the client could not be built on the local stores");
        StoresNotOpen::Unreadable
    })
}

/// Why [`store_client`] could not open a login's stores.
#[derive(Clone, Copy)]
enum StoresNotOpen {
    /// A newer matrix-rat wrote them: this build changes nothing of them.
    Newer,
    /// Anything else (the browser's storage failed just now, say): trying again may do.
    Unreadable,
}

impl StoresNotOpen {
    fn hold(self) -> Hold {
        match self {
            Self::Newer => Hold::Newer,
            Self::Unreadable => Hold::Unreadable,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Newer => NEWER_STORES,
            Self::Unreadable => NO_STORES,
        }
    }
}

impl From<StoresNotOpen> for anyhow::Error {
    fn from(not: StoresNotOpen) -> Self {
        anyhow!(not.text())
    }
}

/// A login's session, before it has stores.
struct NewSession {
    homeserver: String,
    /// What the user typed into the Homeserver field on a fresh login (never resolved
    /// `client.homeserver()`), kept in `mr.homeserver` only after the login succeeds.
    typed_homeserver: Option<String>,
    session: AuthSession,
    login: Login,
    user: String,
    device: String,
    tokens: Tokens,
    give_back: GiveBack,
}

impl NewSession {
    /// The session of a login by password that the server of `client`, a memory client, has
    /// answered with `made`.
    fn of_password_login(
        client: &Client,
        made: &login::v3::Response,
        typed_homeserver: Option<&str>,
    ) -> Self {
        let session = MatrixSession::from(made);
        let named = made.well_known.as_ref();
        let named = named.map(|named| named.homeserver.base_url.as_str());
        let homeserver = super::address_after_login(named, client.homeserver()).to_string();
        Self {
            give_back: GiveBack::Logout {
                homeserver: homeserver.clone(),
            },
            homeserver,
            typed_homeserver: typed_homeserver.map(str::to_owned),
            user: session.meta.user_id.to_string(),
            device: session.meta.device_id.to_string(),
            tokens: session.tokens.clone().into(),
            login: Login::Password,
            session: AuthSession::Matrix(session),
        }
    }

    /// Its tokens, to give back if the login is not kept (a login again's only by
    /// [`give_back_again`]).
    fn unkept(&self) -> Unkept {
        Unkept::new(
            Some(&self.user),
            self.give_back.clone(),
            &self.tokens.access,
            self.tokens.refresh.as_deref(),
        )
    }

    fn record(self, store: String) -> (AuthSession, Record) {
        let record = Record::new(
            self.homeserver,
            store,
            self.login,
            self.user,
            self.device,
            self.tokens,
        );
        (self.session, record)
    }
}

/// A new login gets new stores, made for its device: a new prefix and passphrase. The
/// saved session it replaces is set aside with its passphrase (`record::set_aside`), so
/// that the next start keeps its stores. A login that could not be kept gives its
/// tokens back.
async fn commit_fresh(
    local: &PageStorage,
    new: NewSession,
    options: &WorkerOptions,
    saving: &Saving,
) -> Result<ActiveSession> {
    let unkept = new.unkept();
    // The new stores are the first change.
    saving.begins();
    match commit_new_stores(local, new, options).await {
        Ok(session) => Ok(session),
        Err(err) => {
            unkept.give_back(saving).await;
            Err(err)
        }
    }
}

async fn commit_new_stores(
    local: &PageStorage,
    new: NewSession,
    options: &WorkerOptions,
) -> Result<ActiveSession> {
    let store = record::new_store_prefix(&random()?);
    let passphrase = record::new_passphrase(&random()?);
    let typed_homeserver = new.typed_homeserver.clone();
    let (session, record) = new.record(store);
    let (client, crypto) = store_client(
        &record.homeserver,
        &record.store,
        &passphrase,
        options.back_pagination,
    )
    .await?;
    client.restore_session(session).await.map_err(|_| {
        page::log_kind("the new session could not be started");
        anyhow!(NOT_RESTORED)
    })?;
    // The saved session (one that would not open, say) keeps its stores: its record
    // and passphrase are kept aside until a logout, or 30 days if a newer one follows
    // (`old_logins`).
    let now = crate::crash::now_utc_secs();
    let aside = record::set_aside(local, now).map_err(|not| match not {
        NotSetAside::Full => anyhow!(PREVIOUS_FULL),
        NotSetAside::Refused => anyhow!(NO_STORAGE),
    })?;
    if aside.is_some() {
        page::log_kind("the saved session was set aside with its stores");
    }
    // Both or neither: the old record never pairs with the new stores' passphrase.
    if record::write_new(local, &record, &passphrase).is_err() {
        if let Some(n) = aside {
            record::unset_aside(local, n);
        }
        bail!(NO_STORAGE);
    }
    if let Some(typed) = typed_homeserver.as_deref() {
        record::remember_homeserver(local, typed);
    }
    record::mark_format(local);
    crate::matrix::media_store::configure_browser_retention(&client).await;
    page::log_kind("logged in: new stores");
    Ok(ActiveSession {
        client,
        passphrase,
        in_keyring: false,
        keyring_profile: None,
        crypto,
        target: record.target(),
    })
}

/// A login again of the saved session's account and device: its stores and passphrase
/// stay, the record gets the new tokens (and a login by the browser its client id).
/// Its stores are only ever opened for their own account and device.
async fn commit_kept(
    local: &PageStorage,
    new: NewSession,
    mut saved: Record,
    passphrase: String,
    options: &WorkerOptions,
    saving: &Saving,
) -> Result<ActiveSession> {
    if saved.user != new.user || saved.device != new.device {
        bail!(NOT_RESTORED);
    }
    saving.begins();
    let (client, crypto) = store_client(
        &saved.homeserver,
        &saved.store,
        &passphrase,
        options.back_pagination,
    )
    .await?;
    client.restore_session(new.session).await.map_err(|_| {
        page::log_kind("the renewed session could not be started");
        anyhow!(NOT_RESTORED)
    })?;
    saved.login = new.login;
    if !saved.take_tokens(&new.user, &new.device, new.tokens, None) {
        bail!(NOT_RESTORED);
    }
    saved.write(local).map_err(|_| anyhow!(NO_STORAGE))?;
    record::mark_format(local);
    crate::matrix::media_store::configure_browser_retention(&client).await;
    page::log_kind("logged in again: the stores were kept");
    Ok(ActiveSession {
        client,
        passphrase,
        in_keyring: false,
        keyring_profile: None,
        crypto,
        target: saved.target(),
    })
}

/// Where a login again was asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Again {
    /// On the re-authenticate form (by password): it stays, with its "Log out".
    Form,
    /// By the browser: its answer came to a page start.
    Redirect,
}

/// Gives back the tokens of `new`, a login again for `target` that is not used, unless
/// that could end the device whose keys are here: [`Relogin::ends`] says. The one way for
/// every login again; [`NewSession::unkept`] alone is for a login that made a new device.
async fn give_back_again(new: &NewSession, rule: Relogin, target: (&str, &str), saving: &Saving) {
    if rule.ends(target, (&new.user, &new.device)) {
        new.unkept().give_back(saving).await;
    } else {
        page::log_kind("a login not kept may be of the device in use: not given back");
    }
}

/// After a login again, by [`record::relogin`]'s one rule: the same account and device
/// keep their stores; another device is a new login with new stores (`kept_device: false`,
/// the native note). Another account is not kept; the same device without its stores, their
/// passphrase or its record is not used (new stores would give an old device new keys),
/// and a saved session of another version, a damaged one or another session's is not
/// written over: the tokens are given back ([`give_back_again`]). `target` is the account
/// and device it was for, `passphrase` the stores' one, if there is one.
async fn finish_reauth(
    local: &PageStorage,
    new: NewSession,
    target: (&str, &str),
    passphrase: Option<&str>,
    again: Again,
    options: &WorkerOptions,
    saving: &Saving,
) -> Result<ReauthOutcome> {
    let saved = record::read(local);
    let same_device = (new.user.as_str(), new.device.as_str()) == target;
    let stores = match (&saved, passphrase) {
        // Only the same device's are opened: only then does it matter.
        (Saved::Record(saved), Some(passphrase)) if !passphrase.is_empty() && same_device => {
            let names = page::database_names().await;
            // Never opened on a guess: missing, they would be made anew, with new keys
            // for an old device. Nor are the tokens given back: that would end the
            // device whose stores may well be there.
            let Some(there) = stores_there(names.as_deref(), &saved.store).await else {
                page::log_kind("the stores could not be checked: nothing changed");
                bail!(STORES_NOT_CHECKED);
            };
            there
        }
        (Saved::Record(_) | Saved::None | Saved::OtherVersion | Saved::Damaged, _) => false,
    };
    let rule = record::relogin(
        &saved,
        target,
        (new.user.as_str(), new.device.as_str()),
        stores,
    );
    match (rule, saved, passphrase) {
        (Relogin::Keep, Saved::Record(saved), Some(passphrase)) => {
            let session =
                commit_kept(local, new, saved, passphrase.to_owned(), options, saving).await?;
            Ok(ReauthOutcome {
                session,
                kept_device: true,
            })
        }
        (Relogin::Fresh, _, _) => {
            page::log_kind("logged in again as another device: new stores");
            let session = commit_fresh(local, new, options, saving).await?;
            Ok(ReauthOutcome {
                session,
                kept_device: false,
            })
        }
        (Relogin::OtherAccount, saved, _) => {
            page::log_kind("logged in again as another account: not kept");
            give_back_again(&new, rule, target, saving).await;
            // Whether the form of the session, with its "Log out", is there to go back to.
            let form = match (again, saved) {
                (Again::Form, _) => true,
                (Again::Redirect, Saved::Record(saved)) => !saved.ended,
                (Again::Redirect, Saved::None | Saved::OtherVersion | Saved::Damaged) => false,
            };
            bail!(if form {
                super::other_account(target.0, &new.user)
            } else {
                super::other_account_without_session(target.0, &new.user)
            })
        }
        (Relogin::NotKept, _, _) => {
            page::log_kind("logged in again, but the saved session is not this one's: not kept");
            give_back_again(&new, rule, target, saving).await;
            bail!(NOT_THIS_SESSIONS)
        }
        (Relogin::Keep | Relogin::StoresGone, _, _) => {
            page::log_kind("logged in again, but the device's stores are gone");
            // Its device is ended on purpose, the one exception of `Relogin::ends`.
            give_back_again(&new, Relogin::StoresGone, target, saving).await;
            match again {
                Again::Form => bail!(STORES_GONE_REAUTH),
                Again::Redirect => {
                    // With its device ended, nothing of it is left to use here.
                    record::remove(local);
                    bail!(STORES_GONE_RELOGIN)
                }
            }
        }
    }
}

/// What the login screen says when the server refused a login.
fn refused(err: &matrix_sdk::Error) -> anyhow::Error {
    page::log_kind("the login was refused");
    let why = crate::logsafe::kind(err);
    match why {
        Why::Http { status: 403, .. } => anyhow!("The server refused this user name and password."),
        Why::Network(_) => anyhow!("Could not reach the homeserver."),
        Why::Http { .. } => anyhow!("The login was refused: {}.", explain(err)),
        Why::Io(_) | Why::Word(_) => anyhow!("Could not log in: {}.", explain(err)),
    }
}

// ----- at start -------------------------------------------------------------------

/// The page starts: delete the stores no longer in use, take the answer of a login by
/// the browser (or what is left of one), then restore the saved session, ask to log in
/// again, or show the login screen.
pub async fn restore(_paths: &Paths, options: &WorkerOptions) -> RestoreOutcome {
    // What an earlier start left for the login screen is not this one's.
    forget_back();
    let outcome = restore_here(options).await;
    if matches!(
        outcome,
        RestoreOutcome::Restored(_)
            | RestoreOutcome::Running { .. }
            | RestoreOutcome::LoggedIn { .. }
    ) {
        forget_back();
        if let Some(local) = PageStorage::local() {
            record::mark_format(&local);
        }
    }
    outcome
}

async fn restore_here(options: &WorkerOptions) -> RestoreOutcome {
    let answer = take_answer();
    let kept = take_note().map(str::to_owned);
    let session_storage = PageStorage::session();
    let Some(local) = PageStorage::local() else {
        if let Some(session) = session_storage.as_ref() {
            leftovers::remove_session_keys(session);
        }
        page::log_kind("no localStorage here: no session can be kept");
        return RestoreOutcome::Note(NO_STORAGE.to_owned());
    };
    let databases = page::database_names().await;
    // A newer matrix-rat's session and stores: nothing of them is deleted, opened or
    // changed, and no login is offered (it would set them aside for new ones).
    if let format::Found::Newer(since) = record::format_found(&local)
        && record::anything_kept(&local, databases.as_deref())
    {
        page::log_kind("a newer matrix-rat's session and stores: kept, nothing opened");
        return blocked(Hold::Newer, kept, &format::newer_reason(since.as_deref()));
    }
    // Clean up any leftovers of the phase 1 test build (`mrw.*` and `mrw-*`), before any
    // client opens a database and regardless of `mr.session`'s state.
    let mut changed = clean_leftovers(&local, session_storage.as_ref(), databases.as_deref()).await;
    // Before any client opens a database.
    let logged_out = record::logged_out_stores(&local);
    let deleting = databases
        .as_deref()
        .map(|names| record::start_deletes(&local, names, &logged_out));
    match deleting {
        Some(unused) => {
            let (deleted, all) = delete_databases(&unused).await;
            changed |= deleted;
            // Not once this page may not write any more: the list stays, and the next start
            // finds these stores gone.
            if all && !is_browser_write_fenced() {
                record::forget_logged_out(&local, &logged_out);
            }
        }
        None => page::log_kind("the databases could not be listed: none deleted"),
    }

    let returned = match session_storage.as_ref() {
        Some(session) => oauth::take_return(session, &local, answer, js_sys::Date::now()),
        None if answer.is_some() => Return::Orphan,
        None => Return::Nothing,
    };
    let note = match returned {
        Return::Nothing => kept,
        Return::Stale => {
            page::log_kind("a login under way this tab had finished already: left");
            kept
        }
        Return::Orphan => {
            page::log_kind("an OAuth answer, but no login under way here for it");
            Some(join(kept, oauth::ORPHAN))
        }
        Return::TooLate { pending } => {
            page::log_kind("an OAuth answer after its login had waited too long");
            keep_typed(pending.reauth, pending.typed_homeserver.clone());
            Some(join(kept, oauth::TOO_LATE))
        }
        Return::NotBack { pending } => {
            page::log_kind("a login by the browser did not come back");
            did_not_come_back(&local, &pending);
            keep_typed(pending.reauth, pending.typed_homeserver.clone());
            Some(join(kept, LOGIN_NOT_BACK))
        }
        Return::Answered { pending, search } => {
            let (reauth, typed) = (pending.reauth, pending.typed_homeserver.clone());
            // A login that got far may have made its stores before it failed.
            changed = true;
            match finish_redirect(&local, pending, &search, options).await {
                Ok((session, notice)) => return RestoreOutcome::LoggedIn { session, notice },
                Err(note) => {
                    keep_typed(reauth, typed);
                    Some(join(kept, &note))
                }
            }
        }
    };
    // The list from the start, if nothing since may have deleted or made a database
    // (as on most starts): it is a round trip to the browser's storage.
    let databases = if changed {
        page::database_names().await
    } else {
        databases
    };

    let reset_event_cache = session_storage
        .as_ref()
        .and_then(|session| record::take_event_cache_reset(session, crate::crash::now_utc_secs()));

    match record::read(&local) {
        Saved::None => note.map_or(RestoreOutcome::NoSession, RestoreOutcome::Note),
        Saved::OtherVersion => {
            page::log_kind("the saved session is of another version: kept");
            blocked(Hold::Newer, note, OTHER_VERSION)
        }
        Saved::Damaged => {
            page::log_kind("the saved session could not be read: kept");
            blocked(Hold::Unusable, note, DAMAGED)
        }
        Saved::Record(saved) => {
            restore_record(&local, saved, note, databases, reset_event_cache, options).await
        }
    }
}

/// Whether the stores named `store` are there (their crypto database, which holds the
/// device's keys): by the list of the page's databases (`names`), or, where the browser
/// cannot list them, by asking for that one. `None` when the browser did not say.
async fn stores_there(names: Option<&[String]>, store: &str) -> Option<bool> {
    match names {
        Some(names) => Some(record::stores_exist(names, store)),
        None => page::database_exists(&record::crypto_database(store)).await,
    }
}

/// `databases`: the page's databases as they are now, `None` if they could not be listed.
async fn restore_record(
    local: &PageStorage,
    saved: Record,
    note: Option<String>,
    databases: Option<Vec<String>>,
    reset_event_cache: Option<record::EventCacheReset>,
    options: &WorkerOptions,
) -> RestoreOutcome {
    // The server ended it: the login screen, as with no session; the record keeps its
    // stores until a login sets them aside.
    if saved.ended {
        page::log_kind("the saved session was ended by the server: its stores kept");
        return note.map_or(RestoreOutcome::NoSession, RestoreOutcome::Note);
    }
    let passphrase = match local.read(record::PASSPHRASE) {
        Ok(Some(passphrase)) => passphrase,
        Ok(None) => {
            page::log_kind("the stores' passphrase is missing");
            return blocked(Hold::Unusable, note, NO_PASSPHRASE);
        }
        Err(Unreadable) => {
            page::log_kind("the stores' passphrase could not be read: kept");
            return blocked(Hold::Unreadable, note, PASSPHRASE_UNREAD);
        }
    };
    // Opening stores that are gone would make them anew: an empty crypto store, new
    // keys for an old device. (A login again would do the same.)
    match stores_there(databases.as_deref(), &saved.store).await {
        Some(true) => {}
        Some(false) => {
            page::log_kind("the saved session's stores are gone");
            return blocked(Hold::Unusable, note, STORES_GONE);
        }
        None => {
            page::log_kind("the saved session's stores could not be checked: kept");
            return blocked(Hold::Unreadable, note, STORES_NOT_CHECKED);
        }
    }
    let mut note = note;
    let mut pending_delete_may_block_open = false;
    // Before `store_client` opens IndexedDB: delete ONLY `{store}::event_cache` on rapid
    // crash-loop recovery or user-requested cache reset, preserving crypto keys, state
    // store, `mr.session`, and `mr.passphrase`. Issue `deleteDatabase` only while holding
    // the exclusive `mr.idb` lock so startup never queues behind another tab's open
    // connection; when another tab holds it or Web Locks are unavailable, skip the delete
    // and report the real outcome.
    if let Some(reason) = reset_event_cache {
        let dbs = record::event_cache_reset_databases(&saved.store);
        let outcome = if dbs.is_empty() {
            record::DeleteOutcome::Failed
        } else {
            match page::try_exclusive_idb_lock().await {
                page::ExclusiveIdb::Busy => record::DeleteOutcome::Blocked,
                page::ExclusiveIdb::Unsupported => record::DeleteOutcome::Unsupported,
                page::ExclusiveIdb::TimedOut => record::DeleteOutcome::ProbeTimedOut,
                page::ExclusiveIdb::Held(guard) => {
                    let mut final_outcome = record::DeleteOutcome::Deleted;
                    for db in &dbs {
                        final_outcome = page::delete_database(db).await;
                        if final_outcome != record::DeleteOutcome::Deleted {
                            break;
                        }
                    }
                    drop(guard);
                    if matches!(
                        final_outcome,
                        record::DeleteOutcome::Blocked | record::DeleteOutcome::TimedOut
                    ) {
                        pending_delete_may_block_open = true;
                    }
                    final_outcome
                }
            }
        };
        let (log_kind, notice) = record::event_cache_reset_outcome(reason, outcome);
        page::log_kind(log_kind);
        note = Some(join(note, notice));
    }
    let target = saved.target();
    if saved.needs_reauth() {
        page::log_kind("the saved session asks to log in again");
        return RestoreOutcome::NeedReauth {
            target,
            passphrase,
            in_keyring: false,
            keyring_profile: None,
            reason: note,
        };
    }
    let Some(session) = saved.auth_session() else {
        return blocked(Hold::Unusable, note, DAMAGED);
    };
    let open = store_client(
        &saved.homeserver,
        &saved.store,
        &passphrase,
        options.back_pagination,
    );
    let (client, crypto) = if pending_delete_may_block_open {
        match crate::rt::timeout(page::DATABASE_WAIT, open).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(not)) => return blocked(not.hold(), note, not.text()),
            Err(_) => {
                page::log_kind("the local stores did not open in time after a blocked reset");
                return blocked(Hold::Unreadable, note, NO_STORES);
            }
        }
    } else {
        match open.await {
            Ok(opened) => opened,
            Err(not) => return blocked(not.hold(), note, not.text()),
        }
    };
    if client.restore_session(session).await.is_err() {
        page::log_kind("the saved session could not be restored");
        return blocked(Hold::Unreadable, note, NOT_RESTORED_KEPT);
    }
    crate::matrix::media_store::configure_browser_retention(&client).await;
    page::log_kind("session restored");
    let session = ActiveSession {
        client,
        passphrase,
        in_keyring: false,
        keyring_profile: None,
        crypto,
        target,
    };
    match note {
        Some(notice) => RestoreOutcome::Running {
            session,
            notice: Some(notice),
        },
        None => RestoreOutcome::Restored(session),
    }
}

/// Best-effort logout of the phase 1 test build's device, then unconditional deletion of
/// `mrw.session`, `mrw.passphrase`, `mrw.oauth` and every `mrw-*` IndexedDB database.
/// Whether it went to delete a database.
async fn clean_leftovers(
    local: &PageStorage,
    session: Option<&PageStorage>,
    databases: Option<&[String]>,
) -> bool {
    let session_kv = session.map(|storage| storage as &dyn Kv);
    let Some(found) = leftovers::inspect(local, session_kv, databases) else {
        return false;
    };
    match found.logout {
        LogoutDecision::None => {}
        LogoutDecision::RefusedHomeserver => {
            page::log_kind("skipped logging out the test build's device (homeserver refused)");
        }
        LogoutDecision::Plan(plan) => {
            let ok = logout_leftover(*plan).await;
            page::log_kind(if ok {
                "logged out the test build's device"
            } else {
                "could not log out the test build's device"
            });
        }
    }
    leftovers::remove_keys(local, session_kv);
    for name in &found.databases {
        // A browser that does not answer one is not asked about the rest now.
        if page::delete_database(name).await == record::DeleteOutcome::TimedOut {
            break;
        }
    }
    page::log_kind("removed the test build's leftovers");
    !found.databases.is_empty()
}

async fn logout_leftover(plan: LogoutPlan) -> bool {
    let deadline = crate::time::Instant::now() + LEFTOVER_LOGOUT_TIMEOUT;
    match plan {
        LogoutPlan::Password {
            logout_url,
            access_token,
        } => {
            let bearer = Zeroizing::new(format!("Bearer {}", access_token.as_str()));
            let ok = page::fetch_no_redirect(
                "POST",
                logout_url.as_str(),
                &[
                    ("Authorization", bearer.as_str()),
                    ("Content-Type", "application/json"),
                ],
                Some("{}"),
                deadline,
            )
            .await
            .is_some_and(|response| (200..300).contains(&response.status));
            drop(bearer);
            drop(access_token);
            ok
        }
        LogoutPlan::OAuth {
            metadata_urls,
            client_id,
            access_token,
            refresh_token,
        } => {
            let Some(endpoint) = discover_revocation_endpoint(&metadata_urls, deadline).await
            else {
                return false;
            };
            // Revoke the refresh token first (ends the grant even when the access token
            // has expired), then the access token.
            let mut any = false;
            let mut all_ok = true;
            for (token, hint) in [
                (
                    refresh_token.as_deref().map(String::as_str),
                    "refresh_token",
                ),
                (access_token.as_deref().map(String::as_str), "access_token"),
            ] {
                let Some(token) = token else {
                    continue;
                };
                any = true;
                let body = oauth::revocation_request(token, hint, &client_id);
                let ok = page::fetch_no_redirect(
                    "POST",
                    endpoint.as_str(),
                    &[("Content-Type", "application/x-www-form-urlencoded")],
                    Some(body.as_str()),
                    deadline,
                )
                .await
                .is_some_and(|response| (200..300).contains(&response.status));
                drop(body);
                all_ok &= ok;
            }
            drop(access_token);
            drop(refresh_token);
            any && all_ok
        }
    }
}

async fn discover_revocation_endpoint(
    metadata_urls: &[Url; 2],
    deadline: crate::time::Instant,
) -> Option<Url> {
    for (index, url) in metadata_urls.iter().enumerate() {
        let response = page::fetch_no_redirect(
            "GET",
            url.as_str(),
            &[("Accept", "application/json")],
            None,
            deadline,
        )
        .await?;
        if (200..300).contains(&response.status) {
            return leftovers::parse_revocation_endpoint(&response.body);
        }
        if index == 0 && response.status == 404 {
            continue;
        }
        return None;
    }
    None
}

/// Deletes the databases `unused`: whether the browser was asked to (the list may have
/// changed), and whether it deleted them all. One that is still there (in use in another
/// page, or refused, as to a page that the browser put to sleep meanwhile) stays noted, for a
/// later start to try again.
async fn delete_databases(unused: &[String]) -> (bool, bool) {
    let mut asked = false;
    let mut all = true;
    for name in unused {
        match page::delete_database(name).await {
            record::DeleteOutcome::Deleted => {}
            // A browser that does not answer one is not asked about the rest now: they go
            // at a later start.
            record::DeleteOutcome::TimedOut => return (asked, false),
            record::DeleteOutcome::Blocked
            | record::DeleteOutcome::Unsupported
            | record::DeleteOutcome::ProbeTimedOut
            | record::DeleteOutcome::Failed => all = false,
        }
        asked = true;
    }
    if asked && all {
        page::log_kind("deleted the stores of an earlier login");
    }
    (asked, all)
}

/// The account service did not come back with `pending`'s client id (a page start found
/// the login under way without its answer, or the token endpoint no longer knew it): it
/// goes, from the cache and, for a login again, from the record if that still waits
/// for it ([`Record::drop_client_id`]), so that the next login registers anew.
fn did_not_come_back(local: &PageStorage, pending: &Pending) {
    oauth::forget_client(local, &pending.registered(), &pending.client_id);
    if pending.reauth
        && let Saved::Record(mut saved) = record::read(local)
        && saved.drop_client_id(&pending.client_id)
    {
        let _ = saved.write(local);
    }
}

/// The answer to the login under way: the state checked, the token request, `whoami`
/// and its device, then the session on its stores and the record. Err: what the login
/// screen says.
async fn finish_redirect(
    local: &PageStorage,
    pending: Pending,
    search: &str,
    options: &WorkerOptions,
) -> Result<(ActiveSession, Option<String>), String> {
    let code = match oauth::read_answer(search, &pending) {
        Ok(Answer::Code(code)) => code,
        Ok(Answer::Refused(code)) => {
            page::log_kind("the account service did not log in");
            return Err(oauth::refused_note(code));
        }
        Err(Unusable::OtherService) => {
            page::log_kind("an OAuth answer from another account service");
            return Err(oauth::OTHER_SERVICE.to_owned());
        }
        Err(Unusable::OtherLogin | Unusable::NoCode) => {
            page::log_kind("an OAuth answer that is not for this login");
            return Err(oauth::OTHER_LOGIN.to_owned());
        }
    };
    let token_endpoint = Url::parse(&pending.token_endpoint)
        .ok()
        .filter(oauth::require_https)
        .ok_or_else(|| NOT_REACHED.to_owned())?;
    let homeserver = Url::parse(&pending.homeserver)
        .ok()
        .filter(oauth::https_or_loopback)
        .ok_or_else(|| NOT_REACHED.to_owned())?;

    let http = matrix_sdk::reqwest::Client::new();
    let response = http
        .post(token_endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(oauth::token_request(&pending, &code).to_string())
        .timeout(WAIT)
        .send()
        .await
        .map_err(|_| {
            page::log_kind("the token request failed");
            NOT_REACHED.to_owned()
        })?;
    drop(code);
    let status = response.status();
    let body = Zeroizing::new(response.text().await.map_err(|_| NOT_READ.to_owned())?);
    if !status.is_success() {
        page::log_kind("the token request was refused");
        return Err(match oauth::read_refusal(&body) {
            Refusal::InvalidClient => {
                did_not_come_back(local, &pending);
                match oauth::after_invalid_client(&pending) {
                    AfterInvalidClient::StartAgain => {
                        // As typed, if it was: the login screen shows it.
                        let homeserver = pending
                            .typed_homeserver
                            .clone()
                            .unwrap_or_else(|| pending.homeserver.clone());
                        RESTART.with(|restart| {
                            *restart.borrow_mut() = Some(Restart {
                                homeserver,
                                reauth: pending.reauth,
                            });
                        });
                        oauth::REGISTERING_AGAIN.to_owned()
                    }
                    AfterInvalidClient::GiveUp => oauth::INVALID_CLIENT.to_owned(),
                }
            }
            Refusal::Other(code) => oauth::refused_note(code),
        });
    }
    let granted = oauth::read_granted(&body).ok_or_else(|| {
        page::log_kind("the token answer could not be read");
        NOT_READ.to_owned()
    })?;
    drop(body);
    let give_back = GiveBack::Revoke {
        endpoint: pending.revocation_endpoint.clone(),
        client_id: pending.client_id.clone(),
    };

    // A page's start: there is nobody to stop it.
    let saving = Saving::default();

    // Who the token is for: the account, and the device the stores are made for (the
    // server's, whichever this login asked for).
    let (user, device) = match whoami(&http, &homeserver, &granted.access_token).await {
        Ok(who) => who,
        Err(note) => {
            // A login again was asked to be the device whose stores are here: without a
            // word from the server that it is not, giving the tokens back could end it.
            if !pending.reauth {
                Unkept::new(
                    None,
                    give_back,
                    &granted.access_token,
                    granted.refresh_token.as_deref(),
                )
                .give_back(&saving)
                .await;
            }
            return Err(saving.words(&anyhow!(note)));
        }
    };
    if device != pending.device_id {
        page::log_kind("the server gave another device than the login asked for");
    }

    let meta = SessionMeta {
        user_id: user,
        device_id: OwnedDeviceId::from(device.as_str()),
    };
    let tokens = SessionTokens {
        access_token: granted.access_token,
        refresh_token: granted.refresh_token,
    };
    let new = NewSession {
        homeserver: pending.homeserver.clone(),
        typed_homeserver: pending.typed_homeserver.clone(),
        user: meta.user_id.to_string(),
        device: meta.device_id.to_string(),
        tokens: tokens.clone().into(),
        login: Login::Oauth {
            issuer: pending.issuer.clone(),
            client_id: Some(pending.client_id.clone()),
        },
        give_back,
        session: AuthSession::OAuth(Box::new(OAuthSession {
            client_id: ClientId::new(pending.client_id.clone()),
            user: UserSession { meta, tokens },
        })),
    };
    let committed = if pending.reauth {
        // A login again of the account and device this login was started for (from the
        // tab's `Pending`, not the current record, which another tab may have replaced
        // while this tab was away): by the one rule.
        let confirmed_user = new.user.clone();
        let target = pending.relogin_target(&confirmed_user);
        let passphrase = match local.read(record::PASSPHRASE) {
            Ok(passphrase) => passphrase.map(Zeroizing::new),
            Err(Unreadable) => {
                // Not "the stores are gone": nothing of the session is removed.
                page::log_kind("the stores' passphrase could not be read: nothing changed");
                give_back_again(&new, Relogin::NotKept, target, &saving).await;
                return Err(saving.words(&anyhow!(PASSPHRASE_UNREAD)));
            }
        };
        finish_reauth(
            local,
            new,
            target,
            passphrase.as_deref().map(String::as_str),
            Again::Redirect,
            options,
            &saving,
        )
        .await
        .map(|outcome| {
            let notice = (!outcome.kept_device).then(|| FRESH_STORE.to_owned());
            (outcome.session, notice)
        })
    } else {
        commit_fresh(local, new, options, &saving)
            .await
            .map(|session| (session, None))
    };
    committed.map_err(|err| saving.words(&err))
}

/// `/account/whoami` for `access_token`: the account and the device. Err: what the
/// login screen says.
async fn whoami(
    http: &matrix_sdk::reqwest::Client,
    homeserver: &Url,
    access_token: &str,
) -> Result<(matrix_sdk::ruma::OwnedUserId, String), &'static str> {
    let whoami = format!(
        "{}/_matrix/client/v3/account/whoami",
        homeserver.as_str().trim_end_matches('/')
    );
    let bearer = Zeroizing::new(format!("Bearer {access_token}"));
    let answer = http
        .get(whoami)
        .header("Authorization", bearer.as_str())
        .timeout(WAIT)
        .send()
        .await
        .map_err(|_| {
            page::log_kind("whoami failed");
            NO_WHOAMI
        })?;
    drop(bearer);
    if !answer.status().is_success() {
        page::log_kind("whoami was refused");
        return Err(WHOAMI_REFUSED);
    }
    let body = answer.text().await.map_err(|_| NO_WHOAMI)?;
    oauth::read_whoami(&body).map_err(|_| {
        page::log_kind("whoami named no device, or nothing");
        NOT_CONFIRMED
    })
}

// ----- while a session runs -------------------------------------------------------

/// Writes the soft-logout mark into the record: a reload still asks to log in again,
/// keeping the device and the stores.
pub async fn mark_soft_logout(_paths: &Paths, active: &ActiveSession) -> Result<()> {
    if is_browser_write_fenced() {
        return Ok(());
    }
    let local = local()?;
    match record::read(&local) {
        Saved::Record(mut saved)
            if saved.user == active.target.user_id && saved.device == active.target.device_id =>
        {
            saved.mark_soft_logout();
            saved.write(&local).map_err(|_| anyhow!(NO_STORAGE))
        }
        Saved::Record(_) | Saved::None | Saved::OtherVersion | Saved::Damaged => {
            bail!("no saved session to mark")
        }
    }
}

/// Saves refreshed tokens at once: the old refresh token no longer works. Only into
/// the record of this session; one that is gone (logged out meanwhile) stays gone. It is
/// written in one step, before this waits for anything (natively it is not: `_turn`).
/// Refused while the write fence is up, so that nobody takes the tokens for saved.
pub async fn save_tokens(
    _paths: &Paths,
    client: &Client,
    _passphrase: &str,
    _in_keyring: bool,
    _keyring_profile: Option<&str>,
    _turn: impl Sized,
) -> Result<()> {
    if is_browser_write_fenced() {
        bail!("the session is not this page's to save now");
    }
    let local = local()?;
    let (Some(meta), Some(tokens)) = (client.session_meta(), client.session_tokens()) else {
        return Ok(());
    };
    // A login by the browser's tokens go with the running client's id, which refreshes
    // them (a record whose client id was dropped gets it back).
    let client_id = client.oauth().client_id().map(|id| id.as_str().to_owned());
    record::save_refreshed(
        &local,
        meta.user_id.as_str(),
        meta.device_id.as_str(),
        tokens.into(),
        client_id.as_deref(),
    )
    .map_err(|_| anyhow!("the browser refused to keep the refreshed tokens"))
}

/// The server no longer accepts the saved session: its record stays, marked ended and
/// without its tokens, with its passphrase (`record::keep_ended`), so its stores stay
/// until a login sets them aside or a logout deletes them; a login by the browser left
/// under way goes.
pub async fn forget(_paths: &Paths, target: Option<&ReauthTarget>) -> bool {
    if is_browser_write_fenced() {
        return false;
    }
    let local = PageStorage::local();
    let whose = target.map(|target| (&*target.user_id, &*target.device_id));
    let marked = local.as_ref();
    let marked = marked.is_some_and(|local| record::keep_ended(local, whose));
    forget_under_way(local.as_ref());
    marked
}

/// Before the server is told of a logout: the record and the passphrase go, so that a
/// page closed meanwhile keeps nothing of the session (its stores go at the next start).
/// Nothing is set aside: it is being logged out.
pub async fn drop_before_logout(_paths: &Paths, target: &ReauthTarget) {
    if is_browser_write_fenced() {
        return;
    }
    let local = PageStorage::local();
    if let Some(local) = local.as_ref() {
        record::drop_for_logout(local, &target.user_id);
    }
    forget_under_way(local.as_ref());
}

/// A login by the browser left under way goes.
fn forget_under_way(local: Option<&PageStorage>) {
    if let Some(session) = PageStorage::session() {
        match local {
            Some(local) => oauth::forget_under_way(&session, local, js_sys::Date::now()),
            None => session.remove(oauth::PENDING),
        }
    }
}

/// Logging out: the record, the passphrase and every session set aside go. The SDK
/// keeps its databases open until the page goes, so the app reloads the page
/// (`OsRequest::Reload`) and its start deletes them.
pub async fn clear(_paths: &Paths, target: Option<&ReauthTarget>) {
    if is_browser_write_fenced() {
        return;
    }
    let local = PageStorage::local();
    if let Some(local) = local.as_ref() {
        // Whose session this is: its sessions set aside go with it, those of other
        // accounts (and any, when that is not known) stay.
        let ours = match record::read(local) {
            Saved::Record(saved) => Some(saved.user),
            Saved::None | Saved::OtherVersion | Saved::Damaged => {
                target.map(|target| target.user_id.clone())
            }
        };
        // Noted, so that the next start deletes them even where a damaged place keeps
        // it from telling every store it keeps.
        record::note_logged_out(local, &record::stores_of_user(local, ours.as_deref()));
        record::remove(local);
        record::remove_previous(local, ours.as_deref());
        // With nothing left, its mark speaks for nothing.
        if !record::anything_kept(local, Some(&[])) {
            local.remove(record::FORMAT);
        }
    }
    forget_under_way(local.as_ref());
    page::log_kind("logged out: the stores go at the next start");
}

/// How many sessions set aside at earlier logins are of the account `user_id`: a logout
/// discards them with the session ([`clear`]), and its confirmation says so.
pub async fn own_earlier_stores(_paths: &Paths, user_id: &str) -> usize {
    PageStorage::local().map_or(0, |local| record::previous_of(&local, user_id).len())
}

/// Stores set aside whose send queue was not looked into yet (`matrix::waited`).
pub(in crate::matrix) struct LeftQueue {
    /// What the store that took its texts calls it.
    pub name: String,
    /// Its session ended in this build, not in an older one.
    pub ended_here: bool,
    /// See [`record::Record::gives_drafts`].
    pub gives_drafts: bool,
    /// See [`old_logins::Queue::only_drafts`].
    pub only_drafts: bool,
    queue: old_logins::Queue,
}

/// Those of the account `user_id`, the oldest first.
pub(in crate::matrix) async fn left_queues(_paths: &Paths, user_id: &str) -> Vec<LeftQueue> {
    let queues = PageStorage::local().map(|local| old_logins::left_queues(&local, user_id));
    let queues = queues.unwrap_or_default().into_iter();
    queues
        .map(|queue| LeftQueue {
            name: match queue.only_drafts {
                true => crate::matrix::waited::only_drafts_of(&queue.store),
                false => queue.store.clone(),
            },
            ended_here: queue.ended_here,
            gives_drafts: queue.gives_drafts,
            only_drafts: queue.only_drafts,
            queue,
        })
        .collect()
}

/// The state store with the queue, and only that: a client on it would send. `None` if it is
/// not there.
pub(in crate::matrix) async fn open_queue(
    left: &LeftQueue,
) -> anyhow::Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    let passphrase = PageStorage::local()
        .and_then(|local| old_logins::passphrase_of(&local, &left.queue))
        .ok_or_else(|| anyhow!("its passphrase is gone"));
    open_state_store_of(&left.queue.store, passphrase).await
}

/// The state store of the session that is saved here, if that is the one with this passphrase,
/// and only that store. `None` if it is not there.
pub(in crate::matrix) async fn open_state_store(
    _paths: &Paths,
    passphrase: &str,
) -> anyhow::Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    let stores = PageStorage::local();
    let stores = stores.and_then(|local| record::stores_of_ended(&local, passphrase));
    let Some(stores) = stores else {
        return Err(anyhow!("that session is not the saved one"));
    };
    let passphrase = zeroize::Zeroizing::new(passphrase.to_owned());
    open_state_store_of(&stores, Ok(passphrase)).await
}

/// `store`: the name of the stores, which is that of its database, too.
async fn open_state_store_of(
    store: &str,
    passphrase: anyhow::Result<zeroize::Zeroizing<String>>,
) -> anyhow::Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    // (Opened all the same, it would be made. Where one of the two is gone nobody can read the
    // other: nothing is there any more.)
    let names = page::database_names().await;
    for database in record::state_databases(store) {
        let there = match &names {
            Some(names) => Some(names.contains(&database)),
            None => page::database_exists(&database).await,
        };
        match there {
            Some(true) => {}
            Some(false) => return Ok(None),
            None => return Err(anyhow!("the browser does not say whether it is there")),
        }
    }
    let passphrase = passphrase?;
    page::hold_idb_shared_lock().await;
    let store = matrix_sdk_indexeddb::IndexeddbStateStore::builder()
        .name(store.to_owned())
        .passphrase(passphrase.as_str().to_owned())
        // Nothing in it is dropped.
        .migration_conflict_strategy(matrix_sdk_indexeddb::MigrationConflictStrategy::Raise)
        .build()
        .await
        .map_err(matrix_sdk_base::StoreError::from)?;
    let store = matrix_sdk_base::store::IntoStateStore::into_state_store(store);
    Ok(Some(store))
}

/// Notes at a session set aside that what waited in it is in a newer store: no start looks
/// into it again. Whether it was written.
pub(in crate::matrix) async fn mark_queue_taken(left: &LeftQueue) -> bool {
    PageStorage::local()
        .is_some_and(|local| old_logins::mark_queue_taken(&local, &left.queue).is_ok())
}

// ----- logging in -----------------------------------------------------------------

pub async fn login_password(
    _paths: &Paths,
    homeserver: &str,
    username: &str,
    password: &str,
    options: &WorkerOptions,
    saving: &Saving,
) -> Result<ActiveSession> {
    if homeserver.trim().is_empty() || username.trim().is_empty() || password.is_empty() {
        bail!("homeserver, username and password are all needed");
    }
    let local = local()?;
    let client = memory_client(homeserver.trim()).await?;
    let request = password_login(username.trim(), password, None, DEVICE_NAME);
    let made = saving
        .ask(&client, None, request)
        .await
        .map_err(|err| refused(&err))?;
    let new = NewSession::of_password_login(&client, &made, Some(homeserver));
    drop(client);
    commit_fresh(&local, new, options, saving).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "what a login again keeps of the session it renews, one value each"
)]
pub async fn reauth_password(
    _paths: &Paths,
    target: &ReauthTarget,
    password: &str,
    existing_passphrase: &str,
    _was_in_keyring: bool,
    _keyring_profile: Option<&str>,
    options: &WorkerOptions,
    saving: &Saving,
) -> Result<ReauthOutcome> {
    if password.is_empty() {
        bail!("a password is needed");
    }
    let local = local()?;
    let client = memory_client(&target.homeserver).await?;
    let renewed = (target.user_id.as_str(), target.device_id.as_str());
    let request = password_login(renewed.0, password, Some(renewed.1), DEVICE_NAME);
    let made = saving
        .ask(&client, Some(renewed), request)
        .await
        .map_err(|err| refused(&err))?;
    let new = NewSession::of_password_login(&client, &made, None);
    drop(client);
    finish_reauth(
        &local,
        new,
        (target.user_id.as_str(), target.device_id.as_str()),
        Some(existing_passphrase),
        Again::Form,
        options,
        saving,
    )
    .await
}

/// A login by the browser: the page goes to the account service, and the answer comes
/// to the next page start ([`restore`]). This never ends by itself: dropped (Esc), it
/// gives the login up.
pub async fn login_browser(
    _paths: &Paths,
    homeserver: &str,
    events: &UnboundedSender<MatrixEvent>,
    _options: &WorkerOptions,
) -> Result<ActiveSession> {
    if homeserver.trim().is_empty() {
        bail!("a homeserver is needed");
    }
    let _under_way = start_redirect(homeserver.trim(), None, events).await?;
    std::future::pending().await
}

/// A login again by the browser, with the target's client id and its device's scope.
pub async fn reauth_browser(
    _paths: &Paths,
    target: &ReauthTarget,
    events: &UnboundedSender<MatrixEvent>,
    _existing_passphrase: &str,
    _was_in_keyring: bool,
    _keyring_profile: Option<&str>,
    _options: &WorkerOptions,
) -> Result<ReauthOutcome> {
    let _under_way = start_redirect(&target.homeserver, Some(target), events).await?;
    std::future::pending().await
}

/// A login by the browser under way in this page. Dropped while the page is still here
/// (Esc), the login was given up: its copy goes, and it goes from this tab if it is
/// still the one under way there. Its client id stays: the account service never said
/// it does not know it.
struct UnderWay {
    session: PageStorage,
    local: PageStorage,
    state: String,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        if oauth::give_up(&self.session, &self.local, &self.state, js_sys::Date::now()) {
            page::log_kind("a login by the browser was given up");
        }
        zeroize::Zeroize::zeroize(&mut self.state);
    }
}

/// Registers this page with the account service.
async fn register(
    service: &matrix_sdk::authentication::oauth::OAuth,
    registration: Registration,
    redirect_uri: &str,
    base: &str,
) -> Result<String> {
    let redirect =
        Url::parse(redirect_uri).map_err(|_| anyhow!("The page's address is not one."))?;
    let (kind, client_uri, redirect) = match registration {
        Registration::Web => (ApplicationType::Web, base, redirect),
        Registration::Native => {
            let redirect = super::registered_loopback(&redirect);
            (ApplicationType::Native, CLIENT_URI, redirect)
        }
    };
    let client_uri =
        Url::parse(client_uri).map_err(|_| anyhow!("The page's address is not one."))?;
    let mut metadata = ClientMetadata::new(
        kind,
        vec![OAuthGrantType::AuthorizationCode {
            redirect_uris: vec![redirect],
        }],
        Localized::new(client_uri, []),
    );
    metadata.client_name = Some(Localized::new(CLIENT_NAME.to_owned(), []));
    let metadata = Raw::new(&metadata).map_err(|_| anyhow!("Could not register this page."))?;
    let registered = service.register_client(&metadata).await.map_err(|_| {
        page::log_kind("the account service refused to register this page");
        anyhow!("The account service refused to register this page.")
    })?;
    page::log_kind("registered with the account service");
    Ok(registered.client_id.as_str().to_owned())
}

/// Starts a login by the browser: the server's account service, this page's client id
/// (the target's, the cache's, or a new registration), the PKCE verifier, the state and
/// the device id kept in `sessionStorage`, and the page sent to the account service
/// (`BrowserLoginUrl`, which the app makes a `Navigate`).
async fn start_redirect(
    homeserver: &str,
    reauth: Option<&ReauthTarget>,
    events: &UnboundedSender<MatrixEvent>,
) -> Result<UnderWay> {
    // Taken first: whatever happens to this login, the next is a new one.
    let again = AGAIN.with(|again| again.replace(false));
    let here = page::here().ok_or_else(|| anyhow!("The page's address could not be read."))?;
    let registration = oauth::registration_kind(&here.protocol, &here.hostname)
        .ok_or_else(|| anyhow!(NO_REDIRECT))?;
    let local = local()?;
    let session = PageStorage::session().ok_or_else(|| anyhow!(NO_STORAGE))?;
    let client = memory_client(homeserver).await?;
    let service = client.oauth();
    // As the SDK's `server_metadata`, with the raw answer kept: whether the account
    // service names itself in its answers (RFC 9207), which the SDK does not read.
    let no_browser_login = || {
        page::log_kind("no login by the browser here");
        anyhow!("This homeserver offers no login by the browser; log in with a password.")
    };
    let raw = client
        .send(get_authorization_server_metadata::v1::Request::new())
        .await
        .map_err(|_| no_browser_login())?
        .metadata;
    let iss_required = raw
        .get_field::<bool>("authorization_response_iss_parameter_supported")
        .ok()
        .flatten()
        .unwrap_or(false);
    let metadata = raw.deserialize().map_err(|_| no_browser_login())?;
    metadata.validate_urls().map_err(|_| no_browser_login())?;
    if !oauth::require_https(&metadata.authorization_endpoint)
        || !oauth::require_https(&metadata.token_endpoint)
    {
        page::log_kind("the account service is not on https");
        bail!("The account service is not on https: no login by the browser.");
    }
    let issuer = metadata.issuer.to_string();
    let redirect_uri = here.redirect_uri();
    let resolved = client.homeserver().to_string();
    let at = oauth::Registered {
        issuer: &issuer,
        homeserver: &resolved,
        redirect_uri: &redirect_uri,
    };
    let known = reauth
        .and_then(|target| target.client_id.clone())
        .or_else(|| oauth::cached_client(&local, &at));
    let client_id = match known {
        Some(client_id) => client_id,
        None => {
            let client_id = register(&service, registration, &redirect_uri, &here.base).await?;
            // Best effort: without it the next login registers again.
            let _ = oauth::remember_client(&local, &at, &client_id);
            client_id
        }
    };
    let device_id = reauth.map_or_else(
        || DeviceId::new().to_string(),
        |target| target.device_id.clone(),
    );
    let mut pending = Pending {
        homeserver: resolved,
        issuer,
        client_id,
        token_endpoint: metadata.token_endpoint.to_string(),
        revocation_endpoint: metadata.revocation_endpoint.to_string(),
        redirect_uri,
        state: oauth::state(&random()?),
        verifier: oauth::verifier(&random()?),
        device_id,
        iss_required,
        // Kept in the browser's storage only (this tab's, and the copy until the login is
        // taken), never in an address.
        typed_homeserver: reauth.is_none().then(|| homeserver.to_owned()),
        reauth: reauth.is_some(),
        // As the homeserver typed.
        reauth_user: reauth.map(|target| target.user_id.clone()),
        again,
        copied: false,
    };
    // For the answer to find this login even in a stale `sessionStorage` (oauth::UNDER_WAY).
    pending.copied = oauth::keep_copy(&local, &pending, js_sys::Date::now());
    let url = oauth::authorization_url(
        &metadata.authorization_endpoint,
        &pending,
        reauth.map(|target| target.user_id.as_str()),
    );
    if pending.write(&session).is_err() {
        // Its copy goes with it: no verifier is left behind without a login to answer.
        oauth::give_up(&session, &local, &pending.state, js_sys::Date::now());
        return Err(anyhow!(NO_STORAGE));
    }
    let under_way = UnderWay {
        session,
        local,
        state: pending.state.clone(),
    };
    page::log_kind("going to the account service");
    let _ = events.send(MatrixEvent::BrowserLoginUrl(url.to_string()));
    Ok(under_way)
}
