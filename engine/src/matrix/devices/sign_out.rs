//! Signing out another session of the account. A server lets that through after one more step: the
//! account password, or an approval on the account's web page. In here is which of them it offers,
//! and the request with what the user gave.

use std::time::Duration;

use matrix_sdk::config::RequestConfig;
use matrix_sdk::ruma::api::client::device::delete_devices;
use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::{
    AccountManagementActionData, DeviceDeleteData,
};
use matrix_sdk::ruma::api::client::uiaa::{
    AuthData, AuthType, MatrixUserIdentifier, Password, UiaaInfo, UserIdentifier,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId};
use matrix_sdk::{AuthApi, Client, HttpError};
use zeroize::Zeroizing;

use super::SignOutOutcome;
use crate::matrix::reason::explain;
use crate::rt;

/// Whether the server lets the request through for the account password alone.
pub(in crate::matrix) fn password_offered(info: &UiaaInfo) -> bool {
    offered(info, &AuthType::Password)
}

/// Whether the server lets the request through for `step` alone: one of the ways it offers
/// consists (after what is already done) of that single step.
pub(in crate::matrix) fn offered(info: &UiaaInfo, step: &AuthType) -> bool {
    info.flows.iter().any(|flow| {
        let mut left = flow
            .stages
            .iter()
            .filter(|stage| !info.completed.contains(stage));
        left.next() == Some(step) && left.next().is_none()
    })
}

async fn delete_device(
    client: &Client,
    device: &DeviceId,
    auth: Option<AuthData>,
) -> Result<(), HttpError> {
    let mut request = delete_devices::v3::Request::new(vec![device.to_owned()]);
    request.auth = auth;
    // Never sent twice: the second request carries the password.
    let config = RequestConfig::new().disable_retry();
    client
        .send(request)
        .with_request_config(config)
        .await
        .map(|_| ())
}

/// The server's own page for ending that session, if it advertises one.
async fn web_page(client: &Client, device: &DeviceId) -> Option<String> {
    let metadata = rt::timeout(
        Duration::from_secs(10),
        client.oauth().cached_server_metadata(),
    )
    .await
    .ok()?
    .ok()?;
    let url = metadata.account_management_url_with_action(
        AccountManagementActionData::DeviceDelete(DeviceDeleteData::new(device)),
    )?;
    matches!(url.scheme(), "https" | "http").then(|| url.to_string())
}

/// Whether the server said that it has no such request (`M_UNRECOGNIZED`, or a 404 or
/// 405 without a Matrix error code), as opposed to refusing it.
fn endpoint_gone(err: &HttpError) -> bool {
    if matches!(err.client_api_error_kind(), Some(ErrorKind::Unrecognized)) {
        return true;
    }
    // Bare: an answer with a Matrix code of its own (`M_NOT_FOUND` for a session that
    // is gone already) is a refusal to be shown, not a missing request.
    err.as_client_api_error().is_some_and(|api| {
        matches!(api.status_code.as_u16(), 404 | 405) && api.error_kind().is_none()
    })
}

/// Signs another session out (`POST /delete_devices`). The server answers the first,
/// bare request with the ways it accepts as proof that this is the account's owner.
/// Only the account password is something we can give; with it the request is made
/// once more, and whatever the server says then is final.
pub(super) async fn sign_out(
    client: &Client,
    device_id: &str,
    password: Option<Zeroizing<String>>,
) -> SignOutOutcome {
    let Some(user_id) = client.user_id() else {
        return SignOutOutcome::Failed("Not logged in".to_owned());
    };
    let device: OwnedDeviceId = device_id.into();
    if client.device_id() == Some(&*device) {
        return SignOutOutcome::Failed(
            "This is the session you are using. Use Log out for it.".to_owned(),
        );
    }
    // The password of an account that logged in through its authentication service is typed
    // on that service's own pages and nowhere else; sessions are ended there, too.
    if matches!(client.auth_api(), Some(AuthApi::OAuth(_))) {
        return SignOutOutcome::Web {
            url: web_page(client, &device).await,
        };
    }
    let failed = |err: HttpError| {
        let why = explain(&err);
        SignOutOutcome::Failed(format!("Could not sign the session out: {why}"))
    };
    let info = match delete_device(client, &device, None).await {
        Ok(()) => return SignOutOutcome::Done,
        Err(err) => match err.as_uiaa_response() {
            Some(info) => info.clone(),
            // A homeserver that has handed its accounts to an authentication service
            // does not know this request any more, also for a login from before that:
            // sessions are ended on the service's pages.
            None if endpoint_gone(&err) => {
                return SignOutOutcome::Web {
                    url: web_page(client, &device).await,
                };
            }
            None => return failed(err),
        },
    };
    if !password_offered(&info) {
        return SignOutOutcome::Web {
            url: web_page(client, &device).await,
        };
    }
    let Some(password) = password else {
        return SignOutOutcome::NeedsPassword;
    };
    let mut auth = Password::new(
        UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.to_string())),
        password.as_str().to_owned(),
    );
    drop(password);
    auth.session = info.session.clone();
    match delete_device(client, &device, Some(AuthData::Password(auth))).await {
        Ok(()) => SignOutOutcome::Done,
        Err(err) => match err.as_uiaa_response() {
            // Accepted, but the server wants more than it said.
            Some(again) if again.completed.contains(&AuthType::Password) => SignOutOutcome::Failed(
                "The server wants more than the password to sign a session out. \
                     Use your account's web page or another client."
                    .to_owned(),
            ),
            Some(_) => SignOutOutcome::WrongPassword,
            None if matches!(err.client_api_error_kind(), Some(ErrorKind::Forbidden)) => {
                SignOutOutcome::WrongPassword
            }
            None => failed(err),
        },
    }
}

#[cfg(test)]
mod tests;
