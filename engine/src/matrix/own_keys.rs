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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::ruma::api::client::keys::{get_keys, upload_keys};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::{Client, HttpError};
use matrix_sdk_base::crypto::CryptoStoreError;
use matrix_sdk_base::crypto::types::DeviceKeys;
use tokio::sync::Notify;

use super::crypto_handle::CryptoHandle;
use super::direct::Door;
use super::recovery::sign_after_start;
use crate::{logsafe, rt};

/// All of it together, also when the server does not answer.
const TIME: Duration = Duration::from_secs(30);

/// How long the look waits: shorter in a test.
#[derive(Clone, Copy)]
pub(super) struct Waits<'a> {
    /// Before each question whether something has arrived.
    pub pauses: &'a [Duration],
    /// For one answer of the server. Kept here: in the browser the SDK does not apply a
    /// request's own timeout.
    pub answer: Duration,
}

impl<'a> Waits<'a> {
    pub(super) fn new(pauses: &'a [Duration]) -> Self {
        let answer = Duration::from_secs(10);
        Self { pauses, answer }
    }
}

/// Whether others can encrypt for this device, by what the server has of its keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OwnKeys {
    /// It has them, or did not say that it does not.
    #[default]
    There,
    /// It said that it does not have them. (Being mended, or left to the next start.)
    Gone,
    /// It said clearly that it does not take them again, or has something else in their place:
    /// this device cannot be mended, only a login as a new one helps. (What is in no key backup
    /// is lost with this one: never said for want of an answer.)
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
    /// Has the SDK send what it queued (see `verify::hurry::send_queued`).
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
    /// Something else, or something that nobody can read.
    Others,
}

/// To be run once a session, in the background, after the first answer of the sync: looks
/// whether the server has this device's keys, and then to its signature, which the server can
/// only put on keys it has ([`sign_after_start`]). `went_up`: [`went_up_before`].
pub(super) async fn after_start(
    client: Client,
    door: Door,
    crypto: CryptoHandle,
    went_up: bool,
    fenced: Arc<AtomicBool>,
    found: Found,
    waits: Waits<'_>,
) {
    // Another page has this device then, and looks for itself.
    let fenced = || fenced.load(Ordering::SeqCst) || super::is_browser_write_fenced_any();
    if went_up {
        let work = async {
            let looking = look(&client, &crypto, &fenced, &found, waits);
            if rt::timeout(TIME, looking).await.is_err() {
                tracing::info!("no answer in time about this device's own keys");
            }
        };
        crate::reply_guard::run_or_reply_on_panic("own_keys::look", work, || {}).await;
    }
    if !fenced() && !found.get().missing() {
        sign_after_start(client, door, waits.pauses).await;
    }
}

/// One look, and at most one time that the keys are sent. Without a clear answer nothing is
/// said and nothing is sent: the next start looks again. `fenced` is asked right before
/// anything is written, here or on the server.
pub(super) async fn look(
    client: &Client,
    crypto: &CryptoHandle,
    fenced: &(impl Fn() -> bool + Sync),
    found: &Found,
    waits: Waits<'_>,
) {
    let Some(own) = stored(client, crypto).await else {
        return;
    };
    let theirs = on_server(client, &own, waits.answer).await;
    if fenced() {
        return;
    }
    match theirs {
        None | Some(OnServer::Ours) => return,
        Some(OnServer::Others) => {
            tracing::warn!(
                "nobody can encrypt for this device: the server has other keys under its id. {ONLY_A_NEW_LOGIN}"
            );
            return found.set(OwnKeys::Lost);
        }
        Some(OnServer::Nothing) => found.set(OwnKeys::Gone),
    }
    // With the device its one-time keys went. Said before anything is sent, and the SDK keeps
    // it: should this end between the upload and its answer, the next start finds the device's
    // keys there and has no reason to say it. (If they do not arrive, new one-time keys go up all
    // the same, with the sync. Nobody asks for those of a device that is not there.)
    crypto.no_one_time_keys_left().await;
    if fenced() {
        return;
    }
    // The device's own keys and nothing else. (All others are the SDK's to send, which counts
    // them.)
    let mut request = upload_keys::v3::Request::new();
    request.device_keys = Some(own.to_raw());
    let once = client.request_config().disable_retry();
    let sending = client.send(request).with_request_config(once);
    let sent = rt::timeout(waits.answer, sending).await;
    let why = match &sent {
        Ok(Ok(_)) => None,
        Ok(Err(err)) => Some(logsafe::kind(err)),
        Err(_) => Some(logsafe::TIMED_OUT),
    };
    if let Some(why) = why {
        tracing::warn!(%why, "the server lost this device's keys, and did not say that it has them again");
    }
    let taken = match sent.as_ref().map(|answer| answer.as_ref().map_err(refused)) {
        Ok(Ok(_)) => true,
        // The session ended, which is told in its own way.
        Ok(Err(Some(401))) => return found.set(OwnKeys::There),
        Ok(Err(Some(400 | 403))) => {
            tracing::warn!("nobody can encrypt for this device. {ONLY_A_NEW_LOGIN}");
            return found.set(OwnKeys::Lost);
        }
        // (They can have arrived all the same.)
        Ok(Err(_)) | Err(_) => false,
    };
    let mut there = None;
    for pause in waits.pauses {
        rt::sleep(*pause).await;
        there = on_server(client, &own, waits.answer).await;
        if there == Some(OnServer::Ours) {
            tracing::warn!(
                "the server had lost this device's keys and has them again: what was sent meanwhile stays unreadable here, unless the key backup has its keys"
            );
            // The new one-time keys go now, and not only when the sync is next answered.
            found.hurry.notify_one();
            return found.set(OwnKeys::SentAgain);
        }
    }
    if taken && there.is_some() {
        tracing::warn!(
            "nobody can encrypt for this device: the server took its keys and does not have them. {ONLY_A_NEW_LOGIN}"
        );
        return found.set(OwnKeys::Lost);
    }
    tracing::warn!(
        "whether the server has this device's keys again is not known: the next start looks"
    );
}

/// For the log, where nobody is told in a window.
const ONLY_A_NEW_LOGIN: &str = "Only a new login helps (log out, then log in); messages that are not in the key backup are lost with that";

/// This device's keys as its stores have them, with its own signature, and that of the
/// account's identity if it has one. They are what the account signs with, or they are not
/// given.
async fn stored(client: &Client, crypto: &CryptoHandle) -> Option<DeviceKeys> {
    let store = crypto.open(client)?;
    let (user, device) = (client.user_id()?, client.device_id()?);
    let both = async {
        Ok((
            store.load_account().await?,
            store.get_device(user, device).await?,
        ))
    };
    let both: Result<_, CryptoStoreError> = both.await;
    let (account, known) = match both {
        Ok((account, known)) => (account?, known),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind_any(&err.into()), "could not read this device's own keys");
            return None;
        }
    };
    let made = account.device_keys();
    if made.user_id != user || made.device_id != device {
        return None;
    }
    // (As the account makes them, only its own signature is on them.)
    let known = known.map(|known| known.as_device_keys().clone());
    let own = known.filter(|known| is(known, &made)).unwrap_or(made);
    own.check_self_signature().is_ok().then_some(own)
}

/// `one` has the keys of the device `own`, and that device has signed them: without that nobody
/// takes them.
fn is(one: &DeviceKeys, own: &DeviceKeys) -> bool {
    one.user_id == own.user_id
        && one.device_id == own.device_id
        && one.keys == own.keys
        && one.check_self_signature().is_ok()
}

/// By the server's own words: the SDK keeps this device in its store as it is, whatever the
/// server says of it. `None` where that cannot be told: there was no answer, or it was not the
/// one for this account (the one server that is asked for is among those that failed).
async fn on_server(client: &Client, own: &DeviceKeys, limit: Duration) -> Option<OnServer> {
    let mut request = get_keys::v3::Request::new();
    request
        .device_keys
        .insert(own.user_id.clone(), vec![own.device_id.clone()]);
    let answer = match rt::timeout(limit, client.send(request)).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(err)) => {
            tracing::info!(why = %logsafe::kind(&err), "could not look for this device's own keys");
            return None;
        }
        Err(_) => {
            tracing::info!(why = %logsafe::TIMED_OUT, "could not look for this device's own keys");
            return None;
        }
    };
    if !answer.failures.is_empty() {
        return None;
    }
    let theirs = answer.device_keys.get(&own.user_id);
    let theirs = theirs.and_then(|all| all.get(&own.device_id));
    Some(compare(own, theirs.map(Raw::cast_ref_unchecked)))
}

fn compare(own: &DeviceKeys, theirs: Option<&Raw<DeviceKeys>>) -> OnServer {
    match theirs.map(Raw::deserialize) {
        None => OnServer::Nothing,
        Some(Ok(theirs)) if is(&theirs, own) => OnServer::Ours,
        Some(_) => OnServer::Others,
    }
}

/// The status with which the server said no; `None`: it was no word of a homeserver.
fn refused(err: &HttpError) -> Option<u16> {
    err.client_api_error_kind()?;
    Some(err.as_client_api_error()?.status_code.as_u16())
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{device_id, user_id};
    use matrix_sdk_base::crypto::olm::Account;
    use serde_json::json;

    use super::*;

    fn device() -> DeviceKeys {
        Account::with_device_id(user_id!("@ann:x"), device_id!("ANN")).device_keys()
    }

    /// Missing is only what is not there at all: whatever else the server has under this
    /// device's id is not to be written over.
    #[test]
    fn only_what_this_device_has_signed_is_its_own() {
        let own = device();
        let on = |theirs: serde_json::Value| {
            compare(&own, Some(&Raw::new(&theirs).unwrap().cast_unchecked()))
        };
        assert_eq!(compare(&own, None), OnServer::Nothing);
        let ours = serde_json::to_value(&own).unwrap();
        assert_eq!(on(ours.clone()), OnServer::Ours);
        // What a server adds, and one more signature, change nothing.
        let mut more = ours.clone();
        more["unsigned"] = json!({ "device_display_name": "matrix-rat" });
        more["signatures"]["@ann:x"]["ed25519:self-signing"] = json!("c2lnbmVk");
        assert_eq!(on(more), OnServer::Ours);

        assert_eq!(
            on(serde_json::to_value(device()).unwrap()),
            OnServer::Others
        );
        let without = |part: &str| {
            let mut changed = ours.clone();
            changed[part] = json!({});
            changed
        };
        assert_eq!(on(without("keys")), OnServer::Others);
        assert_eq!(on(without("signatures")), OnServer::Others);
        for unread in [json!({}), json!(null), json!("ANN")] {
            assert_eq!(on(unread), OnServer::Others);
        }
        let mut one = ours.clone();
        one["keys"]
            .as_object_mut()
            .unwrap()
            .remove("curve25519:ANN");
        assert_eq!(on(one), OnServer::Others);
    }
}
