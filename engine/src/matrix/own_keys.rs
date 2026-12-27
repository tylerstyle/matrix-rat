//! Whether the server still hands out this device's keys, which others need to encrypt for it.
//!
//! They go up once, with the first login, and the SDK (0.21) never asks after them again. A
//! server that forgot the device meanwhile (it was signed out elsewhere, or the password was
//! changed) can still take a login on it: with Tuwunel up to 2.1.1, which answers the refresh of
//! such a device with "forbidden", the app keeps the device and its store. Everything looks as
//! before then, and nobody encrypts for the device any more.
//!
//! So a session looks once, after the first answer of its sync ([`after_start`]). Are the keys
//! gone, the same ones are sent again, with the signatures they have here. That is done by the
//! device they belong to, with a login that the server takes: one that was signed out and not
//! logged in again gets no answer, and stays away.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::ruma::api::client::keys::{get_keys, upload_keys};
use matrix_sdk::ruma::{OneTimeKeyAlgorithm, UInt};
use matrix_sdk::{Client, HttpError};
use matrix_sdk_base::crypto::DeviceData;
use matrix_sdk_base::crypto::types::DeviceKeys;
use tokio::sync::Notify;

use super::crypto_handle::CryptoHandle;
use super::recovery::sign_after_start;
use crate::{logsafe, rt};

/// All of it together, also when the server does not answer.
const TIME: Duration = Duration::from_secs(20);

/// Whether others can encrypt for this device, by what the server has of its keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OwnKeys {
    /// It has them, or did not say that it does not.
    #[default]
    There,
    /// It does not have them. (Being mended, or left to the next start.)
    Gone,
    /// It does not have them, and does not take them again or has others in their place: this
    /// device cannot be mended, only a login as a new one helps.
    Lost,
    /// It did not have them, and got them again in this session.
    SentAgain,
}

impl OwnKeys {
    /// As far as is known, nobody can encrypt for this device now.
    pub fn missing(self) -> bool {
        match self {
            Self::Gone | Self::Lost => true,
            Self::There | Self::SentAgain => false,
        }
    }
}

/// What the look at a session's start found, for the status that the app is told
/// ([`super::Security::own_keys`]).
#[derive(Clone)]
pub(super) struct Found {
    now: Arc<Mutex<OwnKeys>>,
    /// Has the status told anew.
    refresh: Arc<Notify>,
    /// Has the SDK send what it queued (see `verify::send_queued`).
    hurry: Arc<Notify>,
}

impl Found {
    pub(super) fn new(refresh: Arc<Notify>, hurry: Arc<Notify>) -> Self {
        let now = Arc::default();
        Self {
            now,
            refresh,
            hurry,
        }
    }

    pub(super) fn get(&self) -> OwnKeys {
        *crate::locks::lock_or_recover(&self.now)
    }

    fn set(&self, keys: OwnKeys) {
        *crate::locks::lock_or_recover(&self.now) = keys;
        self.refresh.notify_one();
    }
}

/// Whether this device's keys went up in an earlier session. To be asked before the sync
/// starts, with which they go up the first time: of a login that is at that, the server may say
/// that it has no keys yet. `false` also while the store does not say.
pub(super) async fn went_up_before(client: &Client, crypto: &CryptoHandle) -> bool {
    let Some(store) = crypto.open(client) else {
        return false;
    };
    match store.load_account().await {
        Ok(account) => account.is_some_and(|account| account.shared()),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind_any(&err.into()), "could not read this device's own keys");
            false
        }
    }
}

/// What the server has under this device's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnServer {
    Ours,
    Nothing,
    Others,
}

/// To be run once a session, in the background, after the first answer of the sync: looks
/// whether the server has this device's keys, and then to its signature, which the server can
/// only put on keys it has ([`sign_after_start`]). `went_up`: [`went_up_before`]. `pauses` are
/// before each question whether something has arrived.
pub(super) async fn after_start(
    client: Client,
    crypto: CryptoHandle,
    went_up: bool,
    fenced: Arc<AtomicBool>,
    found: Found,
    pauses: &[Duration],
) {
    if went_up {
        let work = async {
            let looking = look(&client, &crypto, &fenced, &found, pauses);
            if rt::timeout(TIME, looking).await.is_err() {
                tracing::info!("no answer in time about this device's own keys");
            }
        };
        crate::reply_guard::run_or_reply_on_panic("own_keys::look", work, || {}).await;
    }
    sign_after_start(client, pauses).await;
}

/// One look, and at most one time that the keys are sent. Without a clear answer nothing is
/// said and nothing is sent: the next start looks again.
async fn look(
    client: &Client,
    crypto: &CryptoHandle,
    fenced: &AtomicBool,
    found: &Found,
    pauses: &[Duration],
) {
    let Some(own) = as_stored(client, crypto).await else {
        return;
    };
    match on_server(client, &own).await {
        None | Some(OnServer::Ours) => return,
        Some(OnServer::Others) => {
            tracing::warn!(
                "nobody can encrypt for this device: the server has other keys under its id. Log out and log in again"
            );
            return found.set(OwnKeys::Lost);
        }
        Some(OnServer::Nothing) => found.set(OwnKeys::Gone),
    }
    // Another page has this device now: it looks for itself.
    if fenced.load(Ordering::SeqCst) {
        return;
    }
    let mut request = upload_keys::v3::Request::new();
    request.device_keys = Some(own.as_device_keys().to_raw());
    let left = match client.send(request).await {
        Ok(answer) => answer.one_time_key_counts,
        Err(err) if refused(&err) => {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "nobody can encrypt for this device: the server lost its keys and does not take them again. Log out and log in again"
            );
            return found.set(OwnKeys::Lost);
        }
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "the server lost this device's keys, and they could not be sent again");
            return;
        }
    };
    if !fenced.load(Ordering::SeqCst) && crypto.one_time_keys_left(&counted(left)).await {
        found.hurry.notify_one();
    }
    for pause in pauses {
        rt::sleep(*pause).await;
        match on_server(client, &own).await {
            Some(OnServer::Ours) => {
                tracing::warn!(
                    "the server had lost this device's keys and has them again: what was sent meanwhile stays unreadable here, unless the key backup has its keys"
                );
                return found.set(OwnKeys::SentAgain);
            }
            // (Not `Lost`: it did take ours.)
            Some(OnServer::Nothing | OnServer::Others) | None => {}
        }
    }
    tracing::warn!("this device's keys were sent again, and the server does not show them yet");
}

/// This device as its store has it: its keys with its own signature, and that of the account's
/// identity if it has one.
async fn as_stored(client: &Client, crypto: &CryptoHandle) -> Option<DeviceData> {
    let store = crypto.open(client)?;
    match store
        .get_device(client.user_id()?, client.device_id()?)
        .await
    {
        Ok(own) => own,
        Err(err) => {
            tracing::warn!(why = %logsafe::kind_any(&err.into()), "could not read this device's own keys");
            None
        }
    }
}

/// `None` where that cannot be told: the server did not answer, or not for itself.
async fn on_server(client: &Client, own: &DeviceData) -> Option<OnServer> {
    let (user, device) = (own.user_id(), own.device_id());
    let mut request = get_keys::v3::Request::new();
    request
        .device_keys
        .insert(user.to_owned(), vec![device.to_owned()]);
    let answer = match client.send(request).await {
        Ok(answer) => answer,
        Err(err) => {
            tracing::info!(why = %logsafe::kind(&err), "could not look for this device's own keys");
            return None;
        }
    };
    if !answer.failures.is_empty() {
        return None;
    }
    let theirs = answer.device_keys.get(user).and_then(|all| all.get(device));
    // (Nobody else can read what cannot be read here.)
    let theirs = theirs.and_then(|keys| keys.deserialize_as_unchecked::<DeviceKeys>().ok());
    Some(compare(own.as_device_keys(), theirs.as_ref()))
}

fn compare(own: &DeviceKeys, theirs: Option<&DeviceKeys>) -> OnServer {
    let keys = |of: &DeviceKeys| (of.ed25519_key(), of.curve25519_key());
    match theirs.map(keys) {
        None | Some((None, _) | (_, None)) => OnServer::Nothing,
        Some(theirs) if theirs == keys(own) => OnServer::Ours,
        Some(_) => OnServer::Others,
    }
}

/// The server understood, and said no. Not where it is in trouble, wants to be asked later, or
/// ended the session (which is told in its own way).
fn refused(err: &HttpError) -> bool {
    let status = err
        .as_client_api_error()
        .filter(|_| err.client_api_error_kind().is_some())
        .map(|err| err.status_code.as_u16());
    status.is_some_and(|status| (400..500).contains(&status) && !matches!(status, 401 | 408 | 429))
}

/// The one-time keys that the server says it has. A kind it does not name it has none of; the
/// SDK takes that for no news.
fn counted(mut left: BTreeMap<OneTimeKeyAlgorithm, UInt>) -> BTreeMap<OneTimeKeyAlgorithm, UInt> {
    left.entry(OneTimeKeyAlgorithm::SignedCurve25519)
        .or_default();
    left
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{device_id, user_id};
    use matrix_sdk_base::crypto::olm::Account;

    use super::*;

    fn device() -> DeviceData {
        let account = Account::with_device_id(user_id!("@ann:x"), device_id!("ANN"));
        DeviceData::from_account(&account)
    }

    #[test]
    fn only_both_keys_of_this_device_are_its_own() {
        let (own, other) = (device(), device());
        let own = own.as_device_keys();
        assert_eq!(compare(own, None), OnServer::Nothing);
        assert_eq!(compare(own, Some(own)), OnServer::Ours);
        assert_eq!(compare(own, Some(other.as_device_keys())), OnServer::Others);
        // The signatures do not count: another one may have come, or one gone.
        let mut unsigned = own.clone();
        unsigned.signatures.clear();
        assert_eq!(compare(own, Some(&unsigned)), OnServer::Ours);
        let mut empty = own.clone();
        empty.keys.clear();
        assert_eq!(compare(own, Some(&empty)), OnServer::Nothing);
    }

    #[test]
    fn one_time_keys_that_are_not_named_are_none() {
        let none = counted(BTreeMap::new());
        let kind = OneTimeKeyAlgorithm::SignedCurve25519;
        assert_eq!(none.get(&kind), Some(&UInt::from(0u32)));
        let some = BTreeMap::from([(kind, UInt::from(7u32))]);
        assert_eq!(counted(some.clone()), some);
    }
}
