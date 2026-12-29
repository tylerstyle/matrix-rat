//! Logging in with a user name and a password, for the first time or again. What becomes of a
//! login that worked is in `new_login.rs` and `login_again.rs`.

use anyhow::{Result, bail};

use super::DEVICE_NAME;
use super::homeserver::{LoginAt, discover_memory_client};
use super::login_again::finish_reauth_tracked;
use super::new_login::{Login, commit_fresh_session_tracked};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{ActiveSession, ReauthOutcome, ReauthTarget};
use crate::matrix::keyring::SecretServiceKeyring;
use crate::matrix::saving::{Saving, password_login};
use crate::paths::Paths;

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

pub(in crate::matrix) async fn login_password_tracked(
    paths: &Paths,
    homeserver: &str,
    username: &str,
    password: &str,
    options: &WorkerOptions,
    slot: Option<&crate::matrix::ActiveClientSlot>,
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
pub(in crate::matrix) async fn reauth_password_tracked(
    paths: &Paths,
    target: &ReauthTarget,
    password: &str,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    slot: Option<&crate::matrix::ActiveClientSlot>,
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
