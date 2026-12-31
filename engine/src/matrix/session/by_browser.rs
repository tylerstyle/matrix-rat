//! Logging in on a page that the user's browser opens (OAuth), for the first time or again. The
//! page sends the browser back to a small server that this program runs on this machine for so
//! long.
//!
//! The login by QR code is in `by_code.rs`; how the app logs in when it runs in a browser itself
//! is in `matrix/auth/browser.rs`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use matrix_sdk::Client;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::authentication::oauth::{ClientId, ClientRegistrationData};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedDeviceId, UserId};
use matrix_sdk::utils::local_server::LocalServerBuilder;
use tokio::sync::mpsc::UnboundedSender;
use url::Url;

use super::homeserver::{LoginAt, discover_memory_client};
use super::login_again::finish_reauth_tracked;
use super::new_login::{Login, commit_fresh_session_tracked};
use super::{CLIENT_URI, DEVICE_NAME, by_code};
use crate::matrix::auth::{ActiveSession, ReauthOutcome, ReauthTarget, renews, same_account};
use crate::matrix::keyring::SecretServiceKeyring;
use crate::matrix::saving::{LOGOUT_MOST, NotKept, Saving, session_of};
use crate::matrix::{MatrixEvent, WorkerOptions};
use crate::paths::Paths;

/// What an account service is told of this app, which logs in by `grants`.
pub(super) fn app_metadata(grants: Vec<OAuthGrantType>) -> Result<Raw<ClientMetadata>> {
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
        redirect_uris: vec![crate::matrix::auth::registered_loopback(redirect_uri)],
    }])
}

/// Said when the server names a page to log in on that is not opened.
pub(super) const BAD_LOGIN_PAGE: &str = "the login page this homeserver names is not a web address \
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
pub(super) const NAMED_MOST: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(10)
};

/// The login of `client` at `at`, up to its tokens. The page to approve it on is told to
/// the app, which opens it, only if it is one to open ([`crate::matrix::grant::approval_address`]).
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
        // Only the server itself can say that it has no such login.
        if !err.is_not_supported() && !crate::logsafe::kind(&err).is_refusal() {
            return at.not_taken(&err);
        }
        anyhow!("this homeserver does not offer browser login; use a password")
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
    let authorization = builder.build().await.map_err(|err| at.not_taken(&err))?;
    // A homeserver on plain http may have its login page there as well.
    let plain_http = client.homeserver().scheme() == "http";
    let page = crate::matrix::grant::approval_address(&authorization.url, plain_http)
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
        .map_err(|err| at.not_taken(&err))?;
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
pub(super) async fn device_of_a_first_login(
    client: &Client,
    most: Duration,
) -> Option<OwnedDeviceId> {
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
pub(super) fn got_another_device(client: &Client, named: Option<&str>) -> bool {
    let asked = client.device_id().map(|device| device.as_str());
    let another = named.is_some() && asked.is_some() && named != asked;
    if another {
        tracing::warn!("a first login got another device than it asked for: not kept");
    }
    another
}

/// How long the logout of a login by the browser waits for what the SDK asks the server on
/// its own right after it: well within what an app that closes has for the logout
/// ([`crate::matrix::saving::LOGOUT_CLOSING`]).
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
pub(in crate::matrix) async fn login_browser_tracked(
    paths: &Paths,
    homeserver: &str,
    events: &UnboundedSender<MatrixEvent>,
    options: &WorkerOptions,
    slot: Option<&crate::matrix::ActiveClientSlot>,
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
pub(in crate::matrix) async fn reauth_browser_tracked(
    paths: &Paths,
    target: &ReauthTarget,
    events: &UnboundedSender<MatrixEvent>,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    slot: Option<&crate::matrix::ActiveClientSlot>,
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
mod tests;
