//! The browser's session (docs/WEB-PHASE-2.md §2, "Stores, session and login"), with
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

use anyhow::{Result, anyhow, bail};
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId};
use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
use matrix_sdk_base::cross_process_lock::CrossProcessLockConfig;
use tokio::sync::mpsc::UnboundedSender;
use url::Url;
use zeroize::Zeroizing;

use super::kv::{Kv, PageStorage};
use super::oauth::{
    self, AfterInvalidClient, Answer, Pending, Refusal, Registration, Return, Unusable,
};
use super::record::{self, Login, Record, Saved, Tokens};
pub use super::{ActiveSession, ReauthKind, ReauthOutcome, ReauthTarget, RestoreOutcome};
use super::{LOGIN_NOT_BACK, ReauthDecision, page, verify_reauth_identity};
use crate::logsafe::Why;
use crate::matrix::{MatrixCmd, MatrixEvent, WorkerOptions};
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
const OTHER_VERSION: &str = "The saved session was written by another version of matrix-rat; \
     it was kept. Log in to replace it.";
const DAMAGED: &str = "The saved session could not be read; it was kept. Log in to replace it.";
const NO_PASSPHRASE: &str = "The key of the local stores is missing. Log in again.";
const NO_STORES: &str = "Could not open the local stores. Log in again to start new ones.";
const NOT_RESTORED: &str = "Could not restore your session. Log in again.";
const NOT_REACHED: &str = "The account service could not be reached; try again here.";
const NOT_READ: &str = "The account service's answer could not be read; try again here.";
const FRESH_STORE: &str = "Server issued a new device ID; started a fresh local store.";

thread_local! {
    /// The account service's answer (the page's query), from the shell, for the next
    /// restore only.
    static ANSWER: RefCell<Option<Zeroizing<String>>> = const { RefCell::new(None) };
    /// A login by the browser to start again at once: the token endpoint no longer knew
    /// its client id (`invalid_client`). Taken by the worker ([`take_restart`]).
    static RESTART: RefCell<Option<Restart>> = const { RefCell::new(None) };
    /// The next login by the browser is that start again: it is not started again a
    /// second time (`Pending::again`).
    static AGAIN: Cell<bool> = const { Cell::new(false) };
}

/// A login by the browser to start again: at this homeserver, or a login again of the
/// saved session.
struct Restart {
    homeserver: String,
    reauth: bool,
}

/// The browser's: the login by the browser that starts again by itself after
/// `invalid_client` (once), as the command the user would give: `LoginBrowser` on the
/// login screen (`reauth` false), `ReauthBrowser` when asked to log in again.
pub fn take_restart(reauth: bool) -> Option<MatrixCmd> {
    let restart = RESTART.with(|restart| restart.borrow_mut().take())?;
    if restart.reauth != reauth {
        return None;
    }
    AGAIN.with(|again| again.set(true));
    page::log_kind("the login by the browser starts again with a new registration");
    Some(if reauth {
        MatrixCmd::ReauthBrowser
    } else {
        MatrixCmd::LoginBrowser {
            homeserver: restart.homeserver,
        }
    })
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

/// A client on a login's stores, at the known address (no request: a saved session
/// starts offline too).
async fn store_client(
    homeserver: &str,
    store: &str,
    passphrase: &str,
    back_pagination: bool,
) -> Result<Client> {
    Client::builder()
        .homeserver_url(homeserver)
        .indexeddb_store(store, Some(passphrase))
        // One page holds the stores, as one process does natively: the lease of the
        // SDK's lock between processes would be written to IndexedDB 20 times a second.
        // (Two tabs: an open point of step 11's report.)
        .cross_process_store_config(CrossProcessLockConfig::SingleProcess)
        .with_encryption_settings(encryption_settings())
        .with_threading_support(crate::matrix::threads::SUPPORT)
        .with_enable_automatic_back_pagination(back_pagination)
        .handle_refresh_tokens()
        .build()
        .await
        .map_err(|_| {
            page::log_kind("the local stores could not be opened");
            anyhow!(NO_STORES)
        })
}

/// A login's session, before it has stores.
struct NewSession {
    homeserver: String,
    session: AuthSession,
    login: Login,
    user: String,
    device: String,
    tokens: Tokens,
}

impl NewSession {
    /// The session of a memory client that has just logged in with a password.
    fn of_password_login(client: &Client) -> Result<Self> {
        let session = client
            .matrix_auth()
            .session()
            .ok_or_else(|| anyhow!("The login gave no session."))?;
        Ok(Self {
            homeserver: client.homeserver().to_string(),
            user: session.meta.user_id.to_string(),
            device: session.meta.device_id.to_string(),
            tokens: session.tokens.clone().into(),
            login: Login::Password,
            session: AuthSession::Matrix(session),
        })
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

/// A new login gets new stores: a new prefix and passphrase. The previous stores (and
/// the previous passphrase) go: the next start deletes what the record no longer names.
async fn commit_fresh(
    local: &PageStorage,
    new: NewSession,
    options: &WorkerOptions,
) -> Result<ActiveSession> {
    let store = record::new_store_prefix(&random()?);
    let passphrase = record::new_passphrase(&random()?);
    let (session, record) = new.record(store);
    let client = store_client(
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
    local
        .set(record::PASSPHRASE, &passphrase)
        .and_then(|()| record.write(local))
        .map_err(|_| anyhow!(NO_STORAGE))?;
    page::log_kind("logged in: new stores");
    Ok(ActiveSession {
        client,
        passphrase,
        in_keyring: false,
        target: record.target(),
    })
}

/// A login again of the saved session's account and device: its stores and passphrase
/// stay, the record gets the new tokens (and a login by the browser its client id).
async fn commit_kept(
    local: &PageStorage,
    new: NewSession,
    mut saved: Record,
    passphrase: String,
    options: &WorkerOptions,
) -> Result<ActiveSession> {
    let client = store_client(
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
    if !saved.take_tokens(&new.user, &new.device, new.tokens) {
        bail!(NOT_RESTORED);
    }
    saved.write(local).map_err(|_| anyhow!(NO_STORAGE))?;
    page::log_kind("logged in again: the stores were kept");
    Ok(ActiveSession {
        client,
        passphrase,
        in_keyring: false,
        target: saved.target(),
    })
}

/// After a login again: the same account and device keep their stores; anything else
/// is a new login with new stores (`kept_device: false`, the native note).
async fn finish_reauth(
    local: &PageStorage,
    new: NewSession,
    target: &ReauthTarget,
    passphrase: &str,
    options: &WorkerOptions,
) -> Result<ReauthOutcome> {
    let saved = match record::read(local) {
        Saved::Record(saved)
            if saved.user == target.user_id && saved.device == target.device_id =>
        {
            Some(saved)
        }
        Saved::Record(_) | Saved::None | Saved::OtherVersion | Saved::Damaged => None,
    };
    let decision = verify_reauth_identity(
        &target.user_id,
        &target.device_id,
        Some(&new.user),
        Some(&new.device),
        saved.is_some() && !passphrase.is_empty(),
    );
    match (decision, saved) {
        (ReauthDecision::KeepStore, Some(saved)) => {
            let session = commit_kept(local, new, saved, passphrase.to_owned(), options).await?;
            Ok(ReauthOutcome {
                session,
                kept_device: true,
            })
        }
        (ReauthDecision::KeepStore | ReauthDecision::ReplaceStore { .. }, _) => {
            page::log_kind("logged in again as another device: new stores");
            let session = commit_fresh(local, new, options).await?;
            Ok(ReauthOutcome {
                session,
                kept_device: false,
            })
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
        Why::Http { .. } | Why::Io(_) | Why::Word(_) => anyhow!("The login was refused ({why})."),
    }
}

// ----- at start -------------------------------------------------------------------

/// The page starts: delete the stores no longer in use, take the answer of a login by
/// the browser (or what is left of one), then restore the saved session, ask to log in
/// again, or show the login screen.
pub async fn restore(_paths: &Paths, options: &WorkerOptions) -> RestoreOutcome {
    let answer = take_answer();
    let Some(local) = PageStorage::local() else {
        page::log_kind("no localStorage here: no session can be kept");
        return RestoreOutcome::Blocked(NO_STORAGE.to_owned());
    };
    // Before any client opens a database.
    if let Some(keep) = record::read(&local).stores_in_use() {
        delete_unused(keep).await;
    }

    let returned = match PageStorage::session() {
        Some(session) => oauth::take_return(&session, answer),
        None if answer.is_some() => Return::Orphan,
        None => Return::Nothing,
    };
    let note = match returned {
        Return::Nothing => None,
        Return::Orphan => {
            page::log_kind("an OAuth answer, but no login was started in this tab");
            Some(oauth::ORPHAN.to_owned())
        }
        Return::NotBack { pending } => {
            page::log_kind("a login by the browser did not come back");
            did_not_come_back(&local, &pending);
            Some(LOGIN_NOT_BACK.to_owned())
        }
        Return::Answered { pending, search } => {
            match finish_redirect(&local, pending, &search, options).await {
                Ok((session, notice)) => return RestoreOutcome::Running { session, notice },
                Err(note) => Some(note),
            }
        }
    };

    match record::read(&local) {
        Saved::None => note.map_or(RestoreOutcome::NoSession, RestoreOutcome::Blocked),
        Saved::OtherVersion => {
            page::log_kind("the saved session is of another version: kept");
            RestoreOutcome::Blocked(join(note, OTHER_VERSION))
        }
        Saved::Damaged => {
            page::log_kind("the saved session could not be read: kept");
            RestoreOutcome::Blocked(join(note, DAMAGED))
        }
        Saved::Record(saved) => restore_record(&local, saved, note, options).await,
    }
}

async fn restore_record(
    local: &PageStorage,
    saved: Record,
    note: Option<String>,
    options: &WorkerOptions,
) -> RestoreOutcome {
    let Some(passphrase) = local.get(record::PASSPHRASE) else {
        page::log_kind("the stores' passphrase is missing");
        return RestoreOutcome::Blocked(join(note, NO_PASSPHRASE));
    };
    let target = saved.target();
    if saved.needs_reauth() {
        page::log_kind("the saved session asks to log in again");
        return RestoreOutcome::NeedReauth {
            target,
            passphrase,
            in_keyring: false,
            reason: note,
        };
    }
    let Some(session) = saved.auth_session() else {
        return RestoreOutcome::Blocked(join(note, DAMAGED));
    };
    let client = match store_client(
        &saved.homeserver,
        &saved.store,
        &passphrase,
        options.back_pagination,
    )
    .await
    {
        Ok(client) => client,
        Err(_) => return RestoreOutcome::Blocked(join(note, NO_STORES)),
    };
    if client.restore_session(session).await.is_err() {
        page::log_kind("the saved session could not be restored");
        return RestoreOutcome::Blocked(join(note, NOT_RESTORED));
    }
    page::log_kind("session restored");
    let session = ActiveSession {
        client,
        passphrase,
        in_keyring: false,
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

/// Deletes our databases that the saved session's stores (`keep`) are not.
async fn delete_unused(keep: Option<&str>) {
    let Some(names) = page::database_names().await else {
        page::log_kind("the databases could not be listed: none deleted");
        return;
    };
    let unused = record::unused_databases(&names, keep);
    if unused.is_empty() {
        return;
    }
    for name in &unused {
        page::delete_database(name).await;
    }
    page::log_kind("deleted the stores of an earlier login");
}

/// The account service did not come back with `pending`'s client id: it goes, from the
/// cache and, for a login again, from the record, so that the next login registers
/// anew.
fn did_not_come_back(local: &PageStorage, pending: &Pending) {
    oauth::forget_client(
        local,
        &pending.issuer,
        &pending.redirect_uri,
        &pending.client_id,
    );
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
    let code = match oauth::read_answer(search, &pending.state) {
        Ok(Answer::Code(code)) => code,
        Ok(Answer::Refused(code)) => {
            page::log_kind("the account service did not log in");
            return Err(oauth::refused_note(&code));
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
                        RESTART.with(|restart| {
                            *restart.borrow_mut() = Some(Restart {
                                homeserver: pending.homeserver.clone(),
                                reauth: pending.reauth,
                            });
                        });
                        oauth::REGISTERING_AGAIN.to_owned()
                    }
                    AfterInvalidClient::GiveUp => oauth::INVALID_CLIENT.to_owned(),
                }
            }
            Refusal::Other(code) => oauth::refused_note(&code),
        });
    }
    let granted = oauth::read_granted(&body).ok_or_else(|| {
        page::log_kind("the token answer could not be read");
        NOT_READ.to_owned()
    })?;
    drop(body);

    // Who the token is for, and which device: the one this login asked for.
    let whoami = format!(
        "{}/_matrix/client/v3/account/whoami",
        homeserver.as_str().trim_end_matches('/')
    );
    let bearer = Zeroizing::new(format!("Bearer {}", granted.access_token));
    let answer = http
        .get(whoami)
        .header("Authorization", bearer.as_str())
        .send()
        .await
        .map_err(|_| {
            page::log_kind("whoami failed");
            "Could not reach the homeserver; try again here.".to_owned()
        })?;
    drop(bearer);
    if !answer.status().is_success() {
        page::log_kind("whoami was refused");
        return Err("The homeserver refused the new login; try again here.".to_owned());
    }
    let user = answer
        .text()
        .await
        .ok()
        .and_then(|body| oauth::read_whoami(&body, &pending.device_id).ok())
        .ok_or_else(|| {
            page::log_kind("whoami named another device, or nothing");
            "The homeserver did not confirm the new login; try again here.".to_owned()
        })?;

    let meta = SessionMeta {
        user_id: user,
        device_id: OwnedDeviceId::from(pending.device_id.as_str()),
    };
    let tokens = SessionTokens {
        access_token: granted.access_token,
        refresh_token: granted.refresh_token,
    };
    let new = NewSession {
        homeserver: pending.homeserver.clone(),
        user: meta.user_id.to_string(),
        device: meta.device_id.to_string(),
        tokens: tokens.clone().into(),
        login: Login::Oauth {
            issuer: pending.issuer.clone(),
            client_id: Some(pending.client_id.clone()),
        },
        session: AuthSession::OAuth(Box::new(OAuthSession {
            client_id: ClientId::new(pending.client_id.clone()),
            user: UserSession { meta, tokens },
        })),
    };
    let committed = if pending.reauth {
        // A login again of the saved session: its stores stay if the account and the
        // device are the same.
        let reauth = match record::read(local) {
            Saved::Record(saved) => Some((saved.target(), local.get(record::PASSPHRASE))),
            Saved::None | Saved::OtherVersion | Saved::Damaged => None,
        };
        match reauth {
            Some((target, Some(passphrase))) => {
                finish_reauth(local, new, &target, &passphrase, options)
                    .await
                    .map(|outcome| {
                        let notice = (!outcome.kept_device).then(|| FRESH_STORE.to_owned());
                        (outcome.session, notice)
                    })
            }
            Some((_, None)) | None => commit_fresh(local, new, options)
                .await
                .map(|session| (session, Some(FRESH_STORE.to_owned()))),
        }
    } else {
        commit_fresh(local, new, options)
            .await
            .map(|session| (session, None))
    };
    committed.map_err(|err| err.to_string())
}

// ----- while a session runs -------------------------------------------------------

/// Writes the soft-logout mark into the record: a reload still asks to log in again,
/// keeping the device and the stores.
pub fn mark_soft_logout(_paths: &Paths, active: &ActiveSession) -> Result<()> {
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
/// the record of this session; one that is gone (logged out meanwhile) stays gone.
pub fn save_tokens(
    _paths: &Paths,
    client: &Client,
    _passphrase: &str,
    _in_keyring: bool,
) -> Result<()> {
    let local = local()?;
    let Saved::Record(mut saved) = record::read(&local) else {
        return Ok(());
    };
    let (Some(meta), Some(tokens)) = (client.session_meta(), client.session_tokens()) else {
        return Ok(());
    };
    if saved.take_tokens(
        meta.user_id.as_str(),
        meta.device_id.as_str(),
        tokens.into(),
    ) {
        saved
            .write(&local)
            .map_err(|_| anyhow!("the browser refused to keep the refreshed tokens"))?;
    }
    Ok(())
}

/// Removes the saved session, for when the server no longer accepts it: the record and
/// the passphrase (the stores cannot be read from here on; the next start deletes
/// them), and a login by the browser left under way.
pub async fn forget(_paths: &Paths, _target: Option<&ReauthTarget>) {
    if let Some(local) = PageStorage::local() {
        record::remove(&local);
    }
    if let Some(session) = PageStorage::session() {
        session.remove(oauth::PENDING);
    }
}

/// Logging out: as [`forget`]. The SDK keeps its databases open until the page goes,
/// so the app reloads the page (`OsRequest::Reload`) and its start deletes them.
pub async fn clear(paths: &Paths, target: Option<&ReauthTarget>) {
    forget(paths, target).await;
    page::log_kind("logged out: the stores go at the next start");
}

// ----- logging in -----------------------------------------------------------------

pub async fn login_password(
    _paths: &Paths,
    homeserver: &str,
    username: &str,
    password: &str,
    options: &WorkerOptions,
) -> Result<ActiveSession> {
    if homeserver.trim().is_empty() || username.trim().is_empty() || password.is_empty() {
        bail!("homeserver, username and password are all needed");
    }
    let local = local()?;
    let client = memory_client(homeserver.trim()).await?;
    client
        .matrix_auth()
        .login_username(username.trim(), password)
        .initial_device_display_name(DEVICE_NAME)
        .request_refresh_token()
        .send()
        .await
        .map_err(|err| refused(&err))?;
    let new = NewSession::of_password_login(&client)?;
    drop(client);
    commit_fresh(&local, new, options).await
}

pub async fn reauth_password(
    _paths: &Paths,
    target: &ReauthTarget,
    password: &str,
    existing_passphrase: &str,
    _was_in_keyring: bool,
    options: &WorkerOptions,
) -> Result<ReauthOutcome> {
    if password.is_empty() {
        bail!("a password is needed");
    }
    let local = local()?;
    let client = memory_client(&target.homeserver).await?;
    client
        .matrix_auth()
        .login_username(&target.user_id, password)
        .device_id(&target.device_id)
        .initial_device_display_name(DEVICE_NAME)
        .request_refresh_token()
        .send()
        .await
        .map_err(|err| refused(&err))?;
    let new = NewSession::of_password_login(&client)?;
    drop(client);
    finish_reauth(&local, new, target, existing_passphrase, options).await
}

/// A login by the browser: the page goes to the account service, and the answer comes
/// to the next page start ([`restore`]). This never ends by itself: dropped (Esc, or
/// the page shown again from the back-forward cache), it gives the login up.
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
    _options: &WorkerOptions,
) -> Result<ReauthOutcome> {
    let _under_way = start_redirect(&target.homeserver, Some(target), events).await?;
    std::future::pending().await
}

/// A login by the browser under way in this page. Dropped while the page is still here,
/// the login was given up: it goes, and so does its client id (as when a page start
/// finds it without an answer).
struct UnderWay {
    local: PageStorage,
    session: PageStorage,
    pending: Pending,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.session.remove(oauth::PENDING);
        did_not_come_back(&self.local, &self.pending);
        page::log_kind("a login by the browser was given up");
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
    let (kind, client_uri) = match registration {
        Registration::Web => (ApplicationType::Web, base),
        Registration::Native => (ApplicationType::Native, CLIENT_URI),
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
    let metadata = service.server_metadata().await.map_err(|_| {
        page::log_kind("no login by the browser here");
        anyhow!("This homeserver offers no login by the browser; log in with a password.")
    })?;
    if !oauth::require_https(&metadata.authorization_endpoint)
        || !oauth::require_https(&metadata.token_endpoint)
    {
        page::log_kind("the account service is not on https");
        bail!("The account service is not on https: no login by the browser.");
    }
    let issuer = metadata.issuer.to_string();
    let redirect_uri = here.redirect_uri();
    let known = reauth
        .and_then(|target| target.client_id.clone())
        .or_else(|| oauth::cached_client(&local, &issuer, &redirect_uri));
    let client_id = match known {
        Some(client_id) => client_id,
        None => {
            let client_id = register(&service, registration, &redirect_uri, &here.base).await?;
            // Best effort: without it the next login registers again.
            let _ = oauth::remember_client(&local, &issuer, &redirect_uri, &client_id);
            client_id
        }
    };
    let device_id = reauth.map_or_else(
        || DeviceId::new().to_string(),
        |target| target.device_id.clone(),
    );
    let pending = Pending {
        homeserver: client.homeserver().to_string(),
        issuer,
        client_id,
        token_endpoint: metadata.token_endpoint.to_string(),
        redirect_uri,
        state: oauth::state(&random()?),
        verifier: oauth::verifier(&random()?),
        device_id,
        reauth: reauth.is_some(),
        again,
    };
    let url = oauth::authorization_url(
        &metadata.authorization_endpoint,
        &pending,
        reauth.map(|target| target.user_id.as_str()),
    );
    pending.write(&session).map_err(|_| anyhow!(NO_STORAGE))?;
    let under_way = UnderWay {
        local,
        session,
        pending,
    };
    page::log_kind("going to the account service");
    let _ = events.send(MatrixEvent::BrowserLoginUrl(url.to_string()));
    Ok(under_way)
}
