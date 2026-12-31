//! The account's own identity, which everything else is signed with: making it (setting encryption
//! up), finding out which one the server has, and whether this device knows it for sure. One that
//! was made here and that the server may not have yet is marked in the store ([`UNPUBLISHED`]), so
//! that another one coming later is not taken for a replacement.

use std::future::Future;
use std::sync::Arc;

use matrix_sdk::Client;
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::encryption::CrossSigningKey;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk_base::crypto::types::MasterPubkey;
use tokio::sync::Notify;

use super::{SetUpOutcome, could_not};
use crate::matrix::answer::{Listener as _, Missed, afterwards, caught_within};
use crate::matrix::direct::Door;
use crate::matrix::recovery::{NotPublished, publish};
use crate::matrix::requests::{self, BOTH_TRIES, MANY_REQUESTS};
use crate::matrix::{MatrixEvent, Secret};

/// Does `making`, which sees to it that the server has an identity of the account, and tells what
/// came of it. Once it is there, `looking` fetches it before: the app looks at how things stand
/// when it is told. The status is looked at again in every case.
pub(super) async fn set_up(
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    making: impl Future<Output = SetUpOutcome>,
    looking: impl Future<Output = ()>,
) {
    let missed = |missed| {
        SetUpOutcome::Failed(match missed {
            Missed::Panicked => "Setting up verification failed unexpectedly.".to_owned(),
            Missed::Late => requests::unsure("encryption was set up"),
        })
    };
    let outcome = caught_within("verify::set_up", MANY_REQUESTS, missed, making).await;
    if matches!(outcome, SetUpOutcome::Done) {
        afterwards("verify::own_keys_again", BOTH_TRIES, looking).await;
    }
    events.tell(MatrixEvent::CrossSigningSetUp(outcome));
    refresh.notify_one();
}

/// Sets encryption up as [`VerifyCmd::SetUp`](super::VerifyCmd::SetUp) does.
#[cfg(all(test, not(target_family = "wasm")))]
pub(in crate::matrix) async fn set_up_cross_signing(
    client: &Client,
    password: Option<Secret>,
) -> SetUpOutcome {
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let door = Door::default();
    let making = own_identity_there(client, &door, password);
    set_up(
        events,
        Arc::default(),
        making,
        refresh_own_keys(client, &door),
    )
    .await;
    match told.try_recv() {
        Ok(MatrixEvent::CrossSigningSetUp(outcome)) => outcome,
        other => panic!("not told: {other:?}"),
    }
}

/// Creates the account's cross-signing identity unless it has one ([`publish`]). Servers that
/// follow MSC3967 allow the first upload without a password; others ask for it, or for an
/// approval on the account's web page.
pub(super) async fn own_identity_there(
    client: &Client,
    door: &Door,
    password: Option<Secret>,
) -> SetUpOutcome {
    let failed =
        |err: matrix_sdk::Error| SetUpOutcome::Failed(could_not("set up encryption", &err));
    let Some(user_id) = client.user_id() else {
        return SetUpOutcome::Failed("Not logged in".to_owned());
    };
    let there = match &password {
        // Nothing more to ask, the first time: the SDK looks itself whether there is one.
        None => made_here(client, door).await,
        Some(_) => on_server(client, door, user_id).await.map(Some),
    };
    let asked = match there {
        Ok(None) => false,
        Ok(Some(OnServer::Nothing)) => true,
        Ok(Some(OnServer::Ours)) => return SetUpOutcome::Done,
        Ok(Some(OnServer::Another)) => {
            return SetUpOutcome::Failed(SET_UP_ELSEWHERE.to_owned());
        }
        Err(err) => return failed(err),
    };
    match publish(client, user_id, password, asked).await {
        Ok(()) => SetUpOutcome::Done,
        Err(NotPublished::NeedsPassword { rejected }) => SetUpOutcome::NeedsPassword { rejected },
        Err(NotPublished::Web { url }) => SetUpOutcome::Web { url },
        Err(NotPublished::Failed(err)) => failed(err),
    }
}

/// Remembered in the SDK's store of this login from before the account's identity is made here
/// until the server is known to have it. The SDK keeps an identity it made as one that is verified
/// even when the server did not take it (it wanted a password, and matrix-rat was closed). If
/// another one comes then, nothing was replaced: no device ever had the first.
pub(super) const UNPUBLISHED: &[u8] = b"matrix-rat.identity-unpublished";

/// An identity is about to be made for the account, unless the store has one.
pub(in crate::matrix) async fn making_identity(client: &Client) {
    let Some(own) = client.user_id() else {
        return;
    };
    if !matches!(client.encryption().get_user_identity(own).await, Ok(None)) {
        return;
    }
    let store = client.state_store();
    if let Err(err) = store.set_custom_value(UNPUBLISHED, vec![1]).await {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not mark the identity as not published yet");
    }
}

/// Making it failed: if that was before there was one, none waits to be published.
pub(in crate::matrix) async fn identity_not_made(client: &Client) {
    if let Some(own) = client.user_id()
        && matches!(client.encryption().get_user_identity(own).await, Ok(None))
    {
        identity_is_out(client).await;
    }
}

/// The account's identity on the server, next to the one this device knows for sure.
pub(in crate::matrix) enum OnServer {
    /// The account has none there yet.
    Nothing,
    /// The same one: if it was marked as [`UNPUBLISHED`], it is no more.
    Ours,
    /// Another one, which was fetched. A mark stays until that one took the place of the one
    /// made here ([`own_identity_replaced`]).
    Another,
}

/// Said when encryption was to be set up, and the account has an identity of another app by
/// now.
pub const SET_UP_ELSEWHERE: &str = "Verify this device with your other app: it has set up \
                                    encryption for your account meanwhile.";

/// Asks the server about the identity that was made here, if it is not known to have reached
/// it. `None`: it is, or none was made here.
pub(super) async fn made_here(
    client: &Client,
    door: &Door,
) -> matrix_sdk::Result<Option<OnServer>> {
    match client.user_id() {
        Some(user_id) if identity_unpublished(client).await => {
            on_server(client, door, user_id).await.map(Some)
        }
        _ => Ok(None),
    }
}

/// Asks the server for the account's identity, also before one is uploaded: never over another
/// one, nor while it does not answer. Told apart by the key: that there is one does not say
/// whose it is.
pub(in crate::matrix) async fn on_server(
    client: &Client,
    door: &Door,
    user_id: &UserId,
) -> matrix_sdk::Result<OnServer> {
    let Some(theirs) = published_master_key(client, user_id).await? else {
        return Ok(OnServer::Nothing);
    };
    let ours = client.encryption().get_user_identity(user_id).await?;
    let ours = ours.filter(|ours| ours.is_verified());
    let ours = ours.and_then(|ours| ours.master_key().get_first_key());
    let theirs = serde_json::from_str::<MasterPubkey>(theirs.json().get());
    let theirs = theirs.ok().and_then(|theirs| theirs.get_first_key());
    if ours.is_some() && ours == theirs {
        identity_is_out(client).await;
        return Ok(OnServer::Ours);
    }
    refresh_own_keys(client, door).await;
    Ok(OnServer::Another)
}

/// The server has the identity that was made here, or there is none that it could have.
pub(in crate::matrix) async fn identity_is_out(client: &Client) {
    if !identity_unpublished(client).await {
        return;
    }
    if let Err(err) = client.state_store().remove_custom_value(UNPUBLISHED).await {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not mark the identity as published");
    }
}

/// Whether the identity that was made here is not known to have reached the server.
async fn identity_unpublished(client: &Client) -> bool {
    let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
    matches!(mark, Ok(Some(_)))
}

/// Fetches this account's devices and identity from the server now. New signatures on
/// our own device otherwise only show up when the server next mentions a change, which
/// can take a minute while nothing else happens. While another page has the stores, this waits
/// until they are ours again.
pub(super) async fn refresh_own_keys(client: &Client, door: &Door) {
    if let Some(user_id) = client.user_id()
        && let Err(unsaid) = door
            .ask_for_identity_whenever(client, user_id, BOTH_TRIES)
            .await
    {
        tracing::warn!(why = %unsaid.why(), "could not fetch our own keys");
    }
}

/// Whether this device knows the account's own identity for sure: it compared it with a
/// device that does, or holds its private key. `None` while the store has none or cannot be
/// read.
pub(in crate::matrix) async fn own_identity_verified(client: &Client) -> Option<bool> {
    let encryption = client.encryption();
    let own = encryption.get_user_identity(client.user_id()?).await;
    own.ok().flatten().map(|own| own.is_verified())
}

/// Whether the server has the account's cross-signing identity. Asked directly, because
/// the SDK keeps an identity it created locally even when the upload failed (a server
/// that wants a password, and the user gave none).
pub(super) async fn identity_published(
    client: &Client,
    user_id: &UserId,
) -> matrix_sdk::Result<bool> {
    Ok(published_master_key(client, user_id).await?.is_some())
}

/// The main key of the account's identity, as the server gives it out.
async fn published_master_key(
    client: &Client,
    user_id: &UserId,
) -> matrix_sdk::Result<Option<Raw<CrossSigningKey>>> {
    use matrix_sdk::ruma::api::client::keys::get_keys;
    let mut request = get_keys::v3::Request::new();
    request.device_keys.insert(user_id.to_owned(), Vec::new());
    let mut response = client.send(request).await?;
    Ok(response.master_keys.remove(user_id))
}

/// Whether the account's identity took the place of one this device had verified
/// ([`Security::replaced`]). `false` while the store does not say. Was the one before made
/// here and never published, it is forgotten: the account's is then one like any other that is
/// not verified yet.
///
/// [`Security::replaced`]: super::Security::replaced
pub(in crate::matrix) async fn own_identity_replaced(client: &Client) -> bool {
    let Some(own) = client.user_id() else {
        return false;
    };
    let own = match client.encryption().get_user_identity(own).await {
        Ok(Some(own)) if own.has_verification_violation() => own,
        _ => return false,
    };
    if !identity_unpublished(client).await {
        return true;
    }
    match own.withdraw_verification().await {
        Ok(()) => identity_is_out(client).await,
        Err(err) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not forget an identity that was never published");
        }
    }
    false
}

#[cfg(test)]
mod tests;
