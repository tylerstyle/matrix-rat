//! Logging this app in with a QR code that a device of the account scans.
//!
//! The SDK makes this device's identity keys itself while the login goes on, and brings
//! the account's secrets into the crypto store of the client that logs in: that client
//! works on a store on disk from the start, in a folder of its own beside the profile's
//! ([`Paths::login_store_dir`]). Once the login is complete that very folder becomes the
//! store, by the same steps as for every other login ([`Place`]); until then nothing of
//! the session before is touched.
//!
//! A login that ends in any other way leaves nothing behind: once the server has given
//! this device its tokens it is logged out again, then its stores are closed and their
//! folder is deleted. Dropping [`login`] would skip that, so it is told to stop
//! ([`Stop`]) and waited for. One whose tokens the server says are of another device than
//! the one asked for ends like that, too, by the same rule as a login by the browser
//! ([`got_another_device`]).

use std::future::IntoFuture;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::future::{Fuse, FusedFuture, FutureExt};
use futures::{Stream, StreamExt};
use matrix_sdk::authentication::oauth::ClientRegistrationData;
use matrix_sdk::authentication::oauth::qrcode::{
    CheckCodeSender, DeviceCodeErrorResponseType, GeneratedQrProgress, LoginFailureReason,
    LoginProgress, QRCodeLoginError, SecureChannelError,
};
use matrix_sdk::authentication::oauth::registration::{ClientMetadata, OAuthGrantType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::{Client, reqwest};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use url::Url;
use zeroize::Zeroizing;

use super::by_browser::{NAMED_MOST, app_metadata, device_of_a_first_login, got_another_device};
use super::closing::{close_stores, pause, until_closed};
use super::homeserver::{LoginAt, discover_memory_client};
use super::new_login::{Login, Place};
use super::saved::client_auth;
use super::set_aside::{aside_for, login_takes_entry};
use super::stores::{Opening, generate_passphrase, open_client};
use super::{DEVICE_NAME, on_disk};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{ActiveSession, https_or_loopback, names_this_machine};
use crate::matrix::grant::{CodeData, PATIENCE};
use crate::matrix::keyring::{KeyringBackend, KeyringKey, SecretServiceKeyring};
use crate::matrix::qr_login::{Left, QrLoginEnd, QrLoginStep};
use crate::matrix::requests::STEP;
use crate::matrix::saving::{LOGOUT_CLOSING, Saving};
use crate::paths::Paths;
use crate::rt;

/// Whether the login goes on, as the worker says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::matrix) enum Stop {
    No,
    /// The user stopped it.
    Cancel,
    /// The app is closing, and waits a few seconds at most.
    Quit,
}

/// How long each part may take.
#[derive(Debug, Clone, Copy)]
pub(in crate::matrix) struct Times {
    /// One request.
    pub request: Duration,
    /// The code until it is scanned, then the digits, then the approval.
    pub patience: Duration,
    /// The keys: nobody has to do anything for them.
    pub keys: Duration,
    /// The server's word which device it logged in; without it the login goes on.
    pub named: Duration,
    /// Logging the device out again, and the same while the app is closing: with the
    /// stores to close after it, within what the app waits for its worker then.
    pub log_out: Duration,
    pub log_out_closing: Duration,
    /// Giving the device its name.
    pub rename: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            request: STEP,
            patience: PATIENCE,
            keys: Duration::from_secs(2 * 60),
            named: NAMED_MOST,
            log_out: Duration::from_secs(10),
            log_out_closing: LOGOUT_CLOSING,
            rename: Duration::from_secs(5),
        }
    }
}

/// A login by code, as the worker starts it.
pub(in crate::matrix) struct Attempt<'a> {
    pub paths: &'a Paths,
    /// As the user typed it.
    pub homeserver: &'a str,
    pub options: &'a WorkerOptions,
    pub slot: Option<&'a crate::matrix::ActiveClientSlot>,
    /// What the user typed of the other device's digits.
    pub digits: UnboundedReceiver<u8>,
    pub stop: watch::Receiver<Stop>,
    pub times: Times,
}

/// Why there is no login, and what may be left of it on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::matrix) struct NotLoggedIn {
    pub end: QrLoginEnd,
    pub left: Left,
}

/// Before any device was made.
impl From<QrLoginEnd> for NotLoggedIn {
    fn from(end: QrLoginEnd) -> Self {
        let left = Left::Nothing;
        Self { end, left }
    }
}

/// Logs in with the system's keyring; see [`login_with`].
pub(in crate::matrix) async fn login(
    attempt: Attempt<'_>,
    tell: impl Fn(QrLoginStep),
) -> std::result::Result<ActiveSession, NotLoggedIn> {
    login_with(attempt, &SecretServiceKeyring::new(), tell).await
}

/// Makes a code, sees the login through and keeps it; `tell` is told each step up to the
/// end, which is what comes back. Not to be dropped before that ([`Stop`]).
async fn login_with<K: KeyringBackend>(
    attempt: Attempt<'_>,
    keyring: &K,
    tell: impl Fn(QrLoginStep),
) -> std::result::Result<ActiveSession, NotLoggedIn> {
    let Attempt {
        paths,
        homeserver,
        options,
        slot,
        digits,
        mut stop,
        times,
    } = attempt;
    let start = tokio::select! {
        biased;
        () = stopped(&mut stop) => return Err(QrLoginEnd::Cancelled.into()),
        start = offered(homeserver, times.request) => start?,
    };
    room_for_it(paths).await?;
    let stores = Stores::open(paths, start, slot).await?;
    if let Err((end, approving)) = exchange(&stores, digits, &mut stop, &times, &tell).await {
        return Err(stores.abandon(end, approving, &mut stop, &times).await);
    }
    // Once more: now nothing can change it any more.
    if !stores.goes_on() {
        tracing::warn!("a login by a code ended at an address that is not one to log in at");
        return Err(stores
            .abandon(QrLoginEnd::BadAddress, false, &mut stop, &times)
            .await);
    }
    // The client stays open for this: if the keyring refuses, it logs itself out. (This
    // device is new, so there is no entry of an earlier store that a step cut short here
    // could lose: at most its own is left, which is deleted.)
    let taken = tokio::select! {
        biased;
        () = stopped(&mut stop) => Err(QrLoginEnd::Cancelled),
        taken = stores.take_place(options, keyring) => taken,
    };
    let place = match taken {
        Ok(place) => place,
        // Also where the keyring gave an error: it can have written the entry all the same
        // (its answer came too late, or was not what it was given). Beside the log-out,
        // which is not to wait for a keyring.
        Err(end) => {
            let entry = stores.entry(options, keyring);
            let mut stopping = stop.clone();
            let ((), ended) = tokio::join!(
                forget(entry, keyring, &mut stopping, &times),
                stores.abandon(end, false, &mut stop, &times),
            );
            return Err(ended);
        }
    };
    // From here on it is finished, whoever wants to stop it.
    let active = stores.become_the_store(place, options, slot, &mut stop, &times);
    let active = active.await?;
    name_device(&active.client, &mut stop, times.rename).await;
    Ok(active)
}

/// Waits until the login is to stop.
async fn stopped(stop: &mut watch::Receiver<Stop>) {
    // Nobody left to say it: the worker is gone.
    let _ = stop.wait_for(|stop| *stop != Stop::No).await;
}

/// Asks the server, in memory, whether it has this kind of login. Where it is: where the
/// login starts.
async fn offered(homeserver: &str, budget: Duration) -> std::result::Result<Url, QrLoginEnd> {
    let asking = async {
        let unreachable = |why| {
            tracing::info!(%why, "could not ask for the login by a code");
            if too_many(why) {
                QrLoginEnd::TooManyRequests
            } else if why == crate::logsafe::PLAIN_HTTP {
                QrLoginEnd::NeedsHttps
            } else {
                QrLoginEnd::Unreachable
            }
        };
        let client = discover_memory_client(LoginAt::Typed(homeserver.trim()))
            .await
            .map_err(|err| unreachable(crate::logsafe::kind_any(&err)))?;
        let start = client.homeserver();
        if !https_or_loopback(&start) {
            return Err(QrLoginEnd::NeedsHttps);
        }
        let oauth = client.oauth();
        // The SDK's own check is only for the place where the two devices meet.
        match oauth.server_metadata().await {
            Ok(metadata) if metadata.device_authorization_endpoint.is_some() => {}
            Ok(_) => return Err(QrLoginEnd::NotOffered),
            Err(err) if err.is_not_supported() => return Err(QrLoginEnd::NotOffered),
            Err(err) => return Err(unreachable(crate::logsafe::kind(&err))),
        }
        match oauth.check_qr_login_support().await {
            Ok(support) if support.can_generate() => Ok(start),
            Ok(_) => Err(QrLoginEnd::NotOffered),
            Err(err) => Err(unreachable(crate::logsafe::kind(&err))),
        }
    };
    rt::timeout(budget.saturating_mul(3), asking)
        .await
        .unwrap_or(Err(QrLoginEnd::Unreachable))
}

/// What would stop every login at its end is asked before this one begins: a device
/// approved for nothing would have to be logged out again. Nothing is changed.
async fn room_for_it(paths: &Paths) -> std::result::Result<(), QrLoginEnd> {
    if !until_closed(&paths.store_dir()).await {
        return Err(QrLoginEnd::StoreInUse);
    }
    let files = paths.clone();
    on_disk(move |disk| aside_for(disk, &files).map(drop))
        .await
        .map_err(|_| QrLoginEnd::NoRoomAside)
}

/// Whether a login that began at `start` may go on at `now`, which the other device
/// named: https, or http on this machine; and one that began elsewhere never ends at a
/// server on this machine.
fn may_go_on(start: &Url, now: &Url) -> bool {
    https_or_loopback(now) && (names_this_machine(start) || !names_this_machine(now))
}

/// Whether the token of a login that began at `start` may be sent to `at`, where the
/// server says a login ends: by the same rule as for the login itself, so a server
/// elsewhere does not get one sent to this machine. Where the user typed `http://`
/// (`plain_http`), the login went over it, and its end may, too.
fn may_be_told(start: &Url, plain_http: bool, at: &Url) -> bool {
    may_go_on(start, at) || (plain_http && at.scheme() == "http" && !names_this_machine(at))
}

/// What sends the requests of a login by code. The SDK takes the homeserver the other
/// device names before it asks anybody, so a login that did not begin on this machine
/// sends nothing over plain http, whatever is named.
fn http_client(start: &Url) -> reqwest::ClientBuilder {
    super::http_client(!names_this_machine(start))
}

/// What logs a login's device out: it sends a token, so only to the very address the
/// server named, never on to one that address answers with.
fn revoking_client(start: &Url) -> reqwest::Result<reqwest::Client> {
    revoking(http_client(start))
}

fn revoking(client: reqwest::ClientBuilder) -> reqwest::Result<reqwest::Client> {
    client.redirect(reqwest::redirect::Policy::none()).build()
}

/// What the account service is told of this app. The device code is what this login uses;
/// the browser is what renews it once the server ended the session softly
/// ([`super::reauth_browser_tracked`]), as the same registered app, and some services register
/// none without an address to come back to.
fn metadata() -> Result<Raw<ClientMetadata>> {
    app_metadata(vec![
        OAuthGrantType::AuthorizationCode {
            redirect_uris: vec![Url::parse("http://127.0.0.1/")?],
        },
        OAuthGrantType::DeviceCode,
    ])
}

/// The stores of a login that is not complete, and its client on them.
struct Stores<'a> {
    paths: &'a Paths,
    dir: PathBuf,
    passphrase: Zeroizing<String>,
    client: Client,
    /// For [`WayOut`].
    revoking: reqwest::Client,
    start: Url,
}

impl<'a> Stores<'a> {
    async fn open(
        paths: &'a Paths,
        start: Url,
        slot: Option<&crate::matrix::ActiveClientSlot>,
    ) -> std::result::Result<Self, QrLoginEnd> {
        let not_saved = |why| {
            tracing::warn!(%why, "could not make the stores of a login by a code");
            QrLoginEnd::NotSaved
        };
        let dir = paths.login_store_dir();
        // What an earlier login left that was cut short: never opened again, its
        // passphrase was in memory only.
        if !until_closed(&dir).await || !delete(&dir).await {
            tracing::warn!("what an earlier login by a code left could not be deleted");
            return Err(QrLoginEnd::Leftover);
        }
        let made = |err| not_saved(crate::logsafe::kind(&err));
        let http = http_client(&start).build().map_err(made)?;
        let revoking = revoking_client(&start).map_err(made)?;
        let folder = dir.clone();
        let passphrase = on_disk(move |disk| -> Result<_> {
            let passphrase = Zeroizing::new(generate_passphrase(disk)?);
            std::fs::DirBuilder::new().mode(0o700).create(folder)?;
            Ok(passphrase)
        })
        .await
        .map_err(|err| not_saved(crate::logsafe::kind_any(&err)))?;
        let opened = open_client(Opening {
            dir: dir.clone(),
            // The session's own is made with the store in its place.
            search_dir: None,
            homeserver: start.as_str(),
            passphrase: &passphrase,
            back_pagination: false,
            http: Some(http),
            requests: crate::matrix::requests::patient(),
            slot,
        })
        .await;
        match opened {
            Ok((client, _)) => Ok(Self {
                paths,
                dir,
                passphrase,
                client,
                revoking,
                start,
            }),
            Err(err) => {
                until_closed(&dir).await;
                delete(&dir).await;
                Err(not_saved(crate::logsafe::kind_any(&err)))
            }
        }
    }

    /// Whether the client is still at a server to log in at ([`may_go_on`]).
    fn goes_on(&self) -> bool {
        may_go_on(&self.start, &self.client.homeserver())
    }

    async fn take_place<'k, K: KeyringBackend>(
        &self,
        options: &WorkerOptions,
        keyring: &'k K,
    ) -> std::result::Result<Place<'k, K>, QrLoginEnd>
    where
        'a: 'k,
    {
        let taken = async {
            let (.., target) = client_auth(&self.client)?;
            let passphrase = Some(self.passphrase.clone());
            // Stopped by its own rule: nothing listens to this.
            let saving = Saving::default();
            Place::take(self.paths, &target, passphrase, options, keyring, &saving).await
        };
        taken.await.map_err(|err| {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "a login by a code was not kept");
            QrLoginEnd::NotSaved
        })
    }

    /// The keyring entry this login writes, if it writes one.
    fn entry<K: KeyringBackend>(&self, options: &WorkerOptions, keyring: &K) -> Option<KeyringKey> {
        if !login_takes_entry(options.secret_store, keyring) {
            return None;
        }
        let (.., target) = client_auth(&self.client).ok()?;
        Some(target.keyring_key(&self.paths.profile))
    }

    /// `None` before the server gave the client its tokens: there is nothing to end.
    async fn way_out(&self, times: &Times) -> Option<WayOut> {
        let (http, start) = (self.revoking.clone(), self.start.clone());
        WayOut::of(&self.client, http, start, false, times.log_out_closing).await
    }

    /// Ends a login that is not kept: its device is logged out if it has its tokens, its
    /// stores are closed and deleted. `approving`: it was being approved, so the server
    /// may have made a device whose tokens never came here.
    async fn abandon(
        self,
        end: QrLoginEnd,
        approving: bool,
        stop: &mut watch::Receiver<Stop>,
        times: &Times,
    ) -> NotLoggedIn {
        // Whatever step was shown last: the tokens can have come since.
        let left = match self.way_out(times).await {
            Some(way_out) => way_out.left(out_of_time(stop, times)).await,
            None if approving => Left::IfApproved,
            None => Left::Nothing,
        };
        if !close_stores(self.client, &self.dir).await {
            tracing::warn!("the stores of a login by a code were still open");
        }
        if !delete(&self.dir).await {
            // The next login by a code and a logout try again.
            tracing::warn!("the stores of a login by a code could not be deleted");
        }
        NotLoggedIn { end, left }
    }

    /// The login is complete and its passphrase is kept: its stores are closed, take the
    /// place of the profile's store, and are opened there. If that fails, the device is
    /// logged out again and its stores are deleted, wherever they are; the store of the
    /// session before stays whole where it is then (set aside, if it was already).
    async fn become_the_store<K: KeyringBackend>(
        self,
        place: Place<'_, K>,
        options: &WorkerOptions,
        slot: Option<&crate::matrix::ActiveClientSlot>,
        stop: &mut watch::Receiver<Stop>,
        times: &Times,
    ) -> std::result::Result<ActiveSession, NotLoggedIn> {
        let not_saved = |err: &anyhow::Error| {
            tracing::warn!(why = %crate::logsafe::kind_any(err), "a login by a code was not kept");
        };
        pause(&self.client).await;
        // After the last thing that could renew its tokens.
        let login = match Login::of(&self.client) {
            Ok(login) => login,
            Err(err) => {
                not_saved(&err);
                place.give_back().await;
                return Err(self.abandon(QrLoginEnd::NotSaved, false, stop, times).await);
            }
        };
        let way_out = self.way_out(times).await;
        let Self {
            paths, dir, client, ..
        } = self;
        drop(client);
        let kept = if until_closed(&dir).await {
            match place.move_in(Some(&dir)).await {
                Ok(()) => {
                    let kept = place.open(login, options, slot).await;
                    if kept.is_err() {
                        // The new one: the old one was set aside.
                        until_closed(&paths.store_dir()).await;
                        let files = paths.clone();
                        on_disk(move |_| {
                            let _ = std::fs::remove_file(files.session_file());
                            let _ = std::fs::remove_dir_all(files.search_dir());
                        })
                        .await;
                        delete(&paths.store_dir()).await;
                    }
                    kept
                }
                Err(err) => Err(err),
            }
        } else {
            place.give_back().await;
            Err(anyhow!("the stores of the login are still open"))
        };
        match kept {
            Ok(active) => Ok(active),
            Err(err) => {
                not_saved(&err);
                let left = match way_out {
                    Some(way_out) => way_out.left(out_of_time(stop, times)).await,
                    None => Left::Device,
                };
                delete(&dir).await;
                Err(NotLoggedIn {
                    end: QrLoginEnd::NotSaved,
                    left,
                })
            }
        }
    }
}

/// Deletes the keyring entry of a login that is not kept, where one may have been written.
async fn forget<K: KeyringBackend>(
    entry: Option<KeyringKey>,
    keyring: &K,
    stop: &mut watch::Receiver<Stop>,
    times: &Times,
) {
    let Some(entry) = entry else {
        return;
    };
    let why = tokio::select! {
        deleted = keyring.delete(&entry) => match deleted {
            Ok(()) => return,
            Err(err) => crate::logsafe::kind(&err),
        },
        () = out_of_time(stop, times) => crate::logsafe::TIMED_OUT,
    };
    // It opens nothing any more.
    tracing::info!(%why, "could not delete the keyring entry of a login by a code");
}

/// When undoing a login has had its time: sooner once the app is closing.
async fn out_of_time(stop: &mut watch::Receiver<Stop>, times: &Times) {
    let closing = async {
        let _ = stop.wait_for(|stop| *stop == Stop::Quit).await;
        rt::sleep(times.log_out_closing).await;
    };
    tokio::select! {
        () = rt::sleep(times.log_out) => {}
        () = closing => {}
    }
}

/// Deletes the folder `dir`: whether nothing is left there. Tries once more where
/// something is: one of the SDK's own tasks may just have been opening a connection to a
/// store when that was closed. [`until_closed`] cannot see it before it is open, and it
/// makes its journal again while the folder is being emptied.
pub(super) async fn delete(dir: &Path) -> bool {
    if delete_now(dir).await {
        return true;
    }
    until_closed(dir).await;
    delete_now(dir).await
}

async fn delete_now(dir: &Path) -> bool {
    let dir = dir.to_owned();
    on_disk(move |_| {
        let gone = |found: std::io::Result<std::fs::Metadata>| {
            matches!(found, Err(err) if err.kind() == std::io::ErrorKind::NotFound)
        };
        match std::fs::symlink_metadata(&dir) {
            Ok(found) if found.is_dir() => drop(std::fs::remove_dir_all(&dir)),
            Ok(_) => drop(std::fs::remove_file(&dir)),
            Err(_) => {}
        }
        gone(std::fs::symlink_metadata(&dir))
    })
    .await
}

/// How long to wait before the server is asked once more to log a device out.
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// Logs the login by the browser of `client` out again, within `most`: what may be left
/// of its device. `None`: the server has given it no tokens. The login may have begun on
/// plain http, as the user typed it: then the server may end it there, too.
pub(super) async fn end_browser_login(client: &Client, most: Duration) -> Option<Left> {
    let start = client.homeserver();
    let plain_http = start.scheme() == "http";
    let built = revoking(super::http_client(!plain_http));
    let out_of_time = rt::sleep(most);
    let http = match built {
        Ok(http) => http,
        Err(err) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not log out a device");
            return client.session_tokens().map(|_| Left::Device);
        }
    };
    let way_out = WayOut::of(client, http, start, plain_http, most).await?;
    Some(way_out.left(out_of_time).await)
}

/// What logs a login's device out again: read while its client is still open, of use
/// once that is closed, too. It holds a token, so it has no `Debug`.
struct WayOut {
    http: reqwest::Client,
    /// Where the login began.
    start: Url,
    /// The user typed that address with `http://`.
    plain_http: bool,
    /// Where the server ends a login; not known only if it no longer said so.
    at: Option<Url>,
    client_id: String,
    /// What kind of token it is, in the words of RFC 7009.
    kind: &'static str,
    token: Zeroizing<String>,
}

impl WayOut {
    /// Of the login of `client`: `None` before the server gave it its tokens, for there is
    /// nothing to end. `most`: how long the server's address for it may take to be known.
    async fn of(
        client: &Client,
        http: reqwest::Client,
        start: Url,
        plain_http: bool,
        most: Duration,
    ) -> Option<Self> {
        let oauth = client.oauth();
        let client_id = oauth.client_id()?.to_string();
        let tokens = client.session_tokens()?;
        // Either ends the login, but an access token may have run out by now (some last
        // minutes only), and a server may answer for one it no longer knows as for one it
        // has ended. A refresh token lasts as long as the login, and every server has to
        // take it here. Never both: once the first has ended the login, a server may
        // refuse the second.
        let (kind, token) = match tokens.refresh_token {
            Some(token) => ("refresh_token", token),
            None => ("access_token", tokens.access_token),
        };
        // Asked for when the login registered, at the server it goes on at; so this is
        // no request, but nothing depends on that.
        let known = rt::timeout(most, oauth.cached_server_metadata()).await;
        let at = match known {
            Ok(Ok(metadata)) => Some(metadata.revocation_endpoint),
            Ok(Err(_)) | Err(_) => None,
        };
        Some(Self {
            http,
            start,
            plain_http,
            at,
            client_id,
            kind,
            token: Zeroizing::new(token),
        })
    }

    /// Logs the device out, until `out_of_time`: what may be left of it.
    async fn left(&self, out_of_time: impl Future<Output = ()>) -> Left {
        if self.log_out(out_of_time).await {
            Left::Nothing
        } else {
            Left::Device
        }
    }

    /// Whether the device is gone from the server. The SDK's own logout makes the same
    /// request (RFC 7009), but always with the access token, not over http, which is how
    /// a server on this machine is reached, and once: a login that waited for people has
    /// asked often, and "too many requests" is not the end here.
    async fn log_out(&self, out_of_time: impl Future<Output = ()>) -> bool {
        let told = |at: &&Url| may_be_told(&self.start, self.plain_http, at);
        let Some(at) = self.at.as_ref().filter(told) else {
            tracing::warn!("no address to log out a device whose login was not completed");
            return false;
        };
        let why = tokio::select! {
            revoked = self.revoke(at) => match revoked {
                Ok(()) => return true,
                Err(why) => why,
            },
            () = out_of_time => crate::logsafe::TIMED_OUT,
        };
        tracing::warn!(%why, "could not log out a device whose login was not completed");
        false
    }

    /// Sends the request, again and again while the server cannot take it.
    async fn revoke(&self, at: &Url) -> std::result::Result<(), crate::logsafe::Why> {
        let body = Zeroizing::new(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("token", &self.token)
                .append_pair("token_type_hint", self.kind)
                .append_pair("client_id", &self.client_id)
                .finish(),
        );
        loop {
            let sent = self
                .http
                .post(at.clone())
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(body.as_str().to_owned())
                .send()
                .await;
            let (why, again) = match sent.map(|answer| answer.status()) {
                Ok(status) if status.is_success() => return Ok(()),
                Ok(status) => (
                    crate::logsafe::Why::Http {
                        status: status.as_u16(),
                        code: None,
                    },
                    status.as_u16() == 429 || status.is_server_error(),
                ),
                Err(err) => (crate::logsafe::kind(&err), true),
            };
            if !again {
                return Err(why);
            }
            tracing::info!(%why, "a device is not logged out yet");
            rt::sleep(ASK_AGAIN).await;
        }
    }
}

/// The name of this device in the account's list, which this kind of login cannot give
/// along: one try, and without it the login counts all the same. An app that is closing
/// does not wait for it.
async fn name_device(client: &Client, stop: &mut watch::Receiver<Stop>, budget: Duration) {
    let Some(device) = client.device_id() else {
        return;
    };
    let naming = rt::timeout(budget, client.rename_device(device, DEVICE_NAME));
    let named = tokio::select! {
        biased;
        Ok(_) = stop.wait_for(|stop| *stop == Stop::Quit) => return,
        named = naming => named,
    };
    let why = match named {
        Ok(Ok(_)) => return,
        Ok(Err(err)) => crate::logsafe::kind(&err),
        Err(_) => crate::logsafe::TIMED_OUT,
    };
    tracing::info!(%why, "could not give this device its name");
}

/// Whether the server says that it logged in another device than the one asked for.
async fn is_another_device(client: &Client, most: Duration) -> bool {
    let named = device_of_a_first_login(client, most).await;
    got_another_device(client, named.as_ref().map(|device| device.as_str()))
}

/// The exchange with the other device, up to the login being complete with all its keys and
/// the server having had its time to say which device it is of. Why it ended otherwise, and
/// whether it was being approved then. When this returns, the SDK's part of it is over.
async fn exchange(
    stores: &Stores<'_>,
    digits: UnboundedReceiver<u8>,
    stop: &mut watch::Receiver<Stop>,
    times: &Times,
    tell: &impl Fn(QrLoginStep),
) -> std::result::Result<(), (QrLoginEnd, bool)> {
    let registration = match metadata() {
        Ok(metadata) => ClientRegistrationData::new(metadata),
        Err(_) => return Err((QrLoginEnd::Failed, false)),
    };
    let oauth = stores.client.oauth();
    let login = oauth.login_with_qr_code(Some(&registration)).generate();
    let progress = login.subscribe_to_progress();
    let exchange = login.into_future();
    see_through(stores, progress, exchange, digits, stop, times, tell).await
}

/// [`exchange`] once the SDK has it: its future, and the `progress` it tells.
async fn see_through(
    stores: &Stores<'_>,
    progress: impl Stream<Item = LoginProgress<GeneratedQrProgress>>,
    exchange: impl Future<Output = std::result::Result<(), QRCodeLoginError>>,
    mut digits: UnboundedReceiver<u8>,
    stop: &mut watch::Receiver<Stop>,
    times: &Times,
    tell: &impl Fn(QrLoginStep),
) -> std::result::Result<(), (QrLoginEnd, bool)> {
    let (mut progress, mut exchange) = (pin!(progress), pin!(exchange));
    let mut check: Option<CheckCodeSender> = None;
    let mut approving = false;
    // Up to the code these are requests, one after the other; then people.
    let mut limit = Box::pin(rt::sleep(times.request.saturating_mul(3)));
    let mut out_of_time = QrLoginEnd::Unreachable;
    // Asked once, as soon as there is a session, beside the rest: the account's keys need
    // not come for a device that is not kept.
    let ask = || Box::pin(is_another_device(&stores.client, times.named)).fuse();
    let (mut asked, mut another) = (false, Fuse::terminated());
    let mut over = None;
    loop {
        // The server's word is waited for however the exchange ended: it takes no keys of
        // one device with the tokens of another, and that error does not say why.
        if another.is_terminated()
            && let Some(over) = over.take()
        {
            return over;
        }
        // In this order: a stop is never overtaken, and where the exchange waits for
        // something, its last step is seen before it goes on. One it does not wait after is
        // not: the next one takes its place, or the end comes first.
        tokio::select! {
            biased;
            () = stopped(stop) => return Err((QrLoginEnd::Cancelled, approving)),
            ended = &mut exchange, if over.is_none() => {
                // So the question does not hang on the step that begins it. Without a
                // session there is no device to compare.
                if !asked && stores.client.device_id().is_some() {
                    (asked, another) = (true, ask());
                }
                over = Some(match ended {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        let end = end_of(&err);
                        tracing::info!(
                            ?end,
                            why = %crate::logsafe::kind(&err),
                            "a login by a code was not completed"
                        );
                        Err((end, approving && end != QrLoginEnd::NotApproved))
                    }
                });
            }
            Some(news) = progress.next() => match news {
                LoginProgress::Starting | LoginProgress::Done => {}
                LoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrReady(data)) => {
                    limit = Box::pin(rt::sleep(times.patience));
                    out_of_time = QrLoginEnd::Expired;
                    tell(QrLoginStep::Code(CodeData(data.to_bytes())));
                }
                LoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrScanned(sender)) => {
                    limit = Box::pin(rt::sleep(times.patience));
                    check = Some(sender);
                    tell(QrLoginStep::Scanned);
                }
                LoginProgress::WaitingForToken { user_code } => {
                    approving = true;
                    // The other device has named its homeserver by now.
                    if !stores.goes_on() {
                        tracing::warn!("a login by a code was led to an address that is not one to log in at");
                        return Err((QrLoginEnd::BadAddress, approving));
                    }
                    limit = Box::pin(rt::sleep(times.patience));
                    tell(QrLoginStep::approve(&user_code));
                }
                LoginProgress::SyncingSecrets => {
                    approving = false;
                    limit = Box::pin(rt::sleep(times.keys));
                    out_of_time = QrLoginEnd::Unreachable;
                    tell(QrLoginStep::Keys);
                    if !asked {
                        (asked, another) = (true, ask());
                    }
                }
            },
            is_another = &mut another => {
                if is_another {
                    return Err((QrLoginEnd::OtherDevice, false));
                }
            }
            Some(typed) = digits.recv() => {
                // Once: wrong digits end the exchange.
                if let Some(check) = check.take() {
                    let _ = check.send(typed).await;
                }
            }
            () = &mut limit, if over.is_none() => {
                tracing::info!(end = ?out_of_time, "a login by a code was not completed");
                return Err((out_of_time, approving));
            }
        }
    }
}

/// The server refused a request because there were too many.
fn too_many(why: crate::logsafe::Why) -> bool {
    matches!(why, crate::logsafe::Why::Http { status: 429, .. })
}

/// What the SDK's error comes to. Only its kind is looked at, never its text: an
/// unexpected message of the other device is in it whole, and that can be the one with
/// the account's private keys.
fn end_of(err: &QRCodeLoginError) -> QrLoginEnd {
    use QRCodeLoginError as E;
    if too_many(crate::logsafe::kind(err)) {
        return QrLoginEnd::TooManyRequests;
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "a reason nobody here knows is the other device's own word"
    )]
    match err {
        E::NotFound => QrLoginEnd::Expired,
        E::SecureChannel(SecureChannelError::InvalidCheckCode) => QrLoginEnd::WrongDigits,
        E::SecureChannel(
            SecureChannelError::InvalidIntent | SecureChannelError::UnsupportedQrCodeType,
        )
        | E::UnexpectedMessage { .. } => QrLoginEnd::NoCommonWay,
        E::LoginFailure { reason, .. } => match reason {
            LoginFailureReason::AuthorizationExpired => QrLoginEnd::NotApproved,
            LoginFailureReason::UserCancelled => QrLoginEnd::CancelledThere,
            LoginFailureReason::UnsupportedProtocol
            | LoginFailureReason::UnexpectedMessageReceived => QrLoginEnd::NoCommonWay,
            _ => QrLoginEnd::Failed,
        },
        E::OAuth(cause)
            if matches!(
                cause.as_request_token_error(),
                Some(
                    DeviceCodeErrorResponseType::AccessDenied
                        | DeviceCodeErrorResponseType::ExpiredToken
                )
            ) =>
        {
            QrLoginEnd::NotApproved
        }
        E::ServerReset(_) => QrLoginEnd::BadAddress,
        E::OAuth(_)
        | E::SecureChannel(_)
        | E::CrossProcessRefreshLock(_)
        | E::UserIdDiscovery(_)
        | E::SessionTokens(_)
        | E::DeviceKeyUpload(_)
        | E::SecretImport(_) => {
            if matches!(crate::logsafe::kind(err), crate::logsafe::Why::Network(_)) {
                QrLoginEnd::Unreachable
            } else {
                QrLoginEnd::Failed
            }
        }
    }
}

#[cfg(test)]
mod tests;
