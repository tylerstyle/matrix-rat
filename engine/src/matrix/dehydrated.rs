//! Catching messages while the account is logged out (MSC3814, "dehydrated devices").
//!
//! Off by default. While it is on, the account keeps one more device on the server that
//! runs nowhere: other people's apps give it the keys of their messages like any other
//! device. After the next login the recovery key opens it, and the keys it was given are
//! taken over ([`drain`]). What opens it is a key of its own, kept among the account's
//! secrets under the recovery key, and a copy in the crypto store of the devices that use
//! it.
//!
//! The rule everything here follows: **a stored device is only replaced after it was
//! emptied to the end, or when none is there.** Replaced is the word: the upload of a new
//! one takes the place of the one that is there (MSC3814), which is not deleted first. An
//! upload that fails leaves the old one, empty, to go on catching.
//!
//! The rule holds for the weekly renewal too, although the device that renews is logged in
//! and gets most keys itself. Keys can wait in the stored device that no running device
//! has: from people who write to verified devices only, while this one was not verified
//! yet; from before this device logged in, when the first emptying did not get to its end;
//! from apps whose list of our devices was old when they wrote. So `create` never comes
//! after an error, a time limit or a list without an end; the device then stays, goes on
//! catching, and is tried again.
//! (matrix-sdk 0.21's `start` replaces it each week without looking, which is why it is
//! not used.)
//!
//! One thing at a time: whatever changes the stored device holds the lane
//! ([`Catcher::lane`]). Everything runs in tasks of [`super::devices::Devices`], next to
//! the session's loop, and ends with the session. Not for `matrix-rat serve`.

mod drain;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::secret_storage::SecretStore;
use matrix_sdk::event_handler::EventHandlerDropGuard;
use matrix_sdk::ruma::TransactionId;
use matrix_sdk::ruma::api::client::dehydrated_device::{
    delete_dehydrated_device, get_dehydrated_device,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::secret::request::SecretName;
use matrix_sdk::ruma::events::secret_storage::secret::SecretEventContent;
use matrix_sdk::ruma::events::{AnyGlobalAccountDataEvent, GlobalAccountDataEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk_base::crypto::secret_storage::{AesHmacSha2EncryptedData, SecretStorageKey};
use matrix_sdk_base::crypto::store::types::{
    Changes, DEHYDRATION_KEY_SECRET_NAME, DehydratedDeviceKey,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Mutex, Notify, OwnedMutexGuard};
use zeroize::Zeroizing;

use self::drain::{Drain, Limits, Stored};
use super::MatrixEvent;
use super::crypto_handle::CryptoHandle;
use super::devices::DevicesEvent;
use super::direct::Door;
use super::recovery::RecoveryKey;
use crate::rt;
use crate::time::{Instant, SystemTime, UNIX_EPOCH};

// ----- what the UI sees ---------------------------------------------------------------

/// Whether messages are caught while the account is logged out, as it is on the server
/// now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Catching {
    /// Not asked yet, or the server gave no answer that says it.
    #[default]
    Unknown,
    /// Asked, and the server could not be reached.
    Unreached,
    /// The homeserver has no such thing.
    Unsupported,
    Off,
    /// On for the account: its secret is there.
    On {
        /// The stored device is there too. Without it nothing is caught.
        stored: bool,
        /// This device has the key that opens it (or would open a new one): it keeps the
        /// stored device fresh and can empty it. Without, the recovery key is needed.
        key: bool,
        /// The secret opens with the recovery key of now. It does not when another app
        /// made a new recovery key and left this secret behind.
        current: bool,
        /// The last try to fetch what was caught did not get to its end.
        unfinished: bool,
    },
}

impl Catching {
    /// What is known where asking the server ended with `why`.
    fn not_known(why: Stopped) -> Self {
        match why {
            Stopped::Unsupported => Self::Unsupported,
            Stopped::Unreached => Self::Unreached,
            Stopped::Locked
            | Stopped::Endless
            | Stopped::TooSlow
            | Stopped::TurnedOff
            | Stopped::TurnedOn
            | Stopped::NotVerified
            | Stopped::Fenced
            | Stopped::Failed => Self::Unknown,
        }
    }
}

/// What the user asks for.
pub enum CatchCmd {
    /// Turn it on, or go on with it on this device.
    On {
        key: RecoveryKey,
        /// Said yes to losing what a stored device holds that no key here opens.
        may_lose: bool,
    },
    Off,
    /// Fetch what was caught and make a new stored device, with the key kept here.
    Again,
}

/// Never the recovery key.
impl std::fmt::Debug for CatchCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::On { may_lose, .. } => write!(f, "On(may lose: {may_lose})"),
            Self::Off => f.write_str("Off"),
            Self::Again => f.write_str("Again"),
        }
    }
}

/// How it went. Every text here is ours: none holds what a server or the SDK said.
#[derive(Clone)]
pub enum CatchOutcome {
    On,
    Off,
    /// A stored device is there that neither the account's secret nor this device opens:
    /// what it holds is lost if it is replaced. Nothing was changed. The recovery key goes
    /// back with the question.
    Loses(RecoveryKey),
    /// The recovery key does not fit. Nothing was changed.
    WrongKey,
    Failed(String),
}

/// Never the recovery key.
impl std::fmt::Debug for CatchOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::On => "On",
            Self::Off => "Off",
            Self::Loses(_) => "Loses",
            Self::WrongKey => "WrongKey",
            Self::Failed(_) => "Failed",
        })
    }
}

impl CatchOutcome {
    fn failed(text: &str) -> Self {
        Self::Failed(text.to_owned())
    }
}

/// News of messages being fetched that came while the account was logged out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetching {
    Running {
        /// What was looked at so far.
        events: usize,
        /// The message keys among it that this device did not have.
        keys: usize,
    },
    Done {
        keys: usize,
    },
    /// Why, for the user. `None`: it was tried again unasked, and failed again.
    Failed(Option<&'static str>),
}

// ----- why it stopped -----------------------------------------------------------------

/// Why the stored device was not emptied, or not replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// No key here opens it.
    Locked,
    /// The server's list went on past the limits.
    Endless,
    TooSlow,
    /// It was turned off meanwhile.
    TurnedOff,
    /// It was to be cleared away, but another device turned it on again since.
    TurnedOn,
    /// This device may not make one: it is not verified, or has no signing keys.
    NotVerified,
    /// The write fence is up: whether this device may is not known.
    Fenced,
    Unsupported,
    /// Nobody was there to ask.
    Unreached,
    Failed,
}

impl Stopped {
    /// Logged here as a kind, while the error is still a value.
    fn failed(what: &'static str, err: &(dyn std::error::Error + 'static)) -> Self {
        tracing::warn!(why = %crate::logsafe::kind(err), "{what}");
        if super::reason::nobody_was_reached(err) {
            Self::Unreached
        } else {
            Self::Failed
        }
    }

    /// For the user, after "Could not …: ".
    fn reason(self) -> &'static str {
        match self {
            Self::Locked => "they are locked with another key than the one on this device",
            Self::Endless => {
                "there were too many for one go; what was fetched is kept, the rest is tried \
                 again"
            }
            Self::TooSlow => super::requests::TOO_SLOW,
            Self::TurnedOff => "it was turned off meanwhile",
            Self::TurnedOn => "it was turned on again on another device",
            Self::NotVerified => "this device is not verified",
            Self::Fenced => "another tab is in use",
            Self::Unsupported => "your homeserver does not support it",
            Self::Unreached => crate::logsafe::NOT_REACHED,
            Self::Failed => "the homeserver or this device's store reported an error",
        }
    }
}

// ----- the account's secret -----------------------------------------------------------

fn secret_name() -> SecretName {
    SecretName::from(DEHYDRATION_KEY_SECRET_NAME)
}

/// The secret of the feature among the account's secrets.
struct Secret {
    /// The secret storage key that stands for the recovery key of now, if recovery is on.
    default_key: Option<String>,
    /// The copies of the secret, by the storage key that locks each.
    copies: BTreeMap<
        String,
        Raw<matrix_sdk::ruma::events::secret_storage::secret::SecretEncryptedData>,
    >,
}

impl Secret {
    /// Fetched, not read from what the sync brought: what follows from it (a stored device
    /// deleted, or made anew) is too much to do on yesterday's news.
    async fn fetch(client: &Client, budget: Duration) -> Result<Self, Stopped> {
        let work = async {
            let default = client
                .encryption()
                .secret_storage()
                .fetch_default_key_id()
                .await
                .map_err(|err| Stopped::failed("could not ask for the recovery key's id", &err))?;
            let content = client
                .account()
                .fetch_account_data(GlobalAccountDataEventType::from(secret_name()))
                .await
                .map_err(|err| Stopped::failed("could not ask for a secret", &err))?;
            Ok(Self {
                // Account data cannot be deleted, only emptied: what does not read as an
                // id or a secret is none (as the SDK takes it).
                default_key: default
                    .and_then(|raw| raw.deserialize().ok())
                    .map(|key| key.key_id),
                copies: content
                    .and_then(|raw| raw.deserialize_as_unchecked::<SecretEventContent>().ok())
                    .map(|content| content.encrypted)
                    .unwrap_or_default(),
            })
        };
        rt::timeout(budget, work)
            .await
            .map_err(|_| Stopped::TooSlow)?
    }

    /// Whether the feature is on for the account. Without recovery there is no way to the
    /// stored device after a logout: another app turned recovery off, and with it this.
    fn on(&self) -> bool {
        self.default_key.is_some() && !self.copies.is_empty()
    }

    /// Whether the recovery key of now opens it.
    fn current(&self) -> bool {
        self.default_key
            .as_ref()
            .is_some_and(|id| self.copies.contains_key(id))
    }

    /// Tells the secret of now from a later one, as far as that shows without the recovery
    /// key: its copy for the recovery key of now, by the code that seals it.
    fn mark(&self) -> Option<String> {
        self.mark_of(self.default_key.as_ref()?)
    }

    /// [`Self::mark`], with the copy under `id` as the one for the recovery key of now.
    fn mark_of(&self, id: &str) -> Option<String> {
        let seal = self.copies.get(id)?.get_field::<String>("mac").ok()??;
        Some(format!("{id} {seal}"))
    }

    /// The copy under `id`, opened with `storage`.
    fn open(&self, id: &str, storage: &SecretStorageKey) -> Option<DehydratedDeviceKey> {
        let data = self
            .copies
            .get(id)?
            .deserialize_as_unchecked::<AesHmacSha2EncryptedData>()
            .ok()?;
        // `decrypt` checks the copy's MAC first: only a holder of the key can have made it.
        let plain = storage
            .decrypt(&data, &secret_name())
            .map(Zeroizing::new)
            .ok()?;
        DehydratedDeviceKey::from_base64(std::str::from_utf8(&plain).ok()?).ok()
    }
}

fn same(one: &DehydratedDeviceKey, other: &DehydratedDeviceKey) -> bool {
    Zeroizing::new(one.to_base64()) == Zeroizing::new(other.to_base64())
}

// ----- what this device remembers -----------------------------------------------------

/// Kept in the crypto store, which is encrypted (the state store's own values are not).
const BOOK: &str = "matrix-rat.dehydrated";

/// What this device knows of the stored device from before.
#[derive(Default, Serialize, Deserialize)]
struct Book {
    /// The stored device seen last. The server does not say how old one is: another one
    /// than the last time is a new one, whoever made it.
    #[serde(default)]
    device: Option<String>,
    /// Since when it has been this one, in milliseconds since 1970.
    #[serde(default)]
    since: u64,
    /// Emptying it did not get to its end: tried again.
    #[serde(default)]
    unfinished: bool,
    /// The account's secret ([`Secret::mark`]) that our copy of the key was last known to
    /// be the same as.
    ///
    /// A stored device made with another key than the account's secret holds would catch
    /// messages that no recovery key opens. Our copy is that other key if the feature was
    /// turned off and on again elsewhere while this device was away. Whether it is shows
    /// in two ways: it opens the stored device that is there, or the secret has not
    /// changed since. With neither, this device makes none and asks for the recovery key.
    #[serde(default)]
    secret: Option<String>,
    /// Our copy of the key opens the stored device, but is known not to be the account's:
    /// the recovery key showed that the secret holds another one. Kept to empty that
    /// device with, never to make a new one.
    #[serde(default)]
    apart: bool,
    /// It was turned off here, and the stored device is not known to be deleted: tried
    /// again, on a device without a copy of the key too, for as long as the feature stays
    /// off.
    #[serde(default)]
    undeleted: bool,
}

impl Book {
    /// Notes the stored device `id`; another one than before starts anew.
    fn sees(&mut self, id: &str) {
        if self.device.as_deref() != Some(id) {
            self.device = Some(id.to_owned());
            self.since = now();
            self.unfinished = false;
        }
    }

    /// The stored device was emptied and is to be replaced now. Until another one is seen
    /// it is due at every look.
    fn emptied(&mut self) {
        self.unfinished = false;
        self.since = 0;
    }

    /// Whether our copy of the key is known to be the one in `secret`.
    fn sure_of(&self, secret: &Secret) -> bool {
        !self.apart && self.secret.is_some() && self.secret == secret.mark()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

// ----- the worker side ----------------------------------------------------------------

/// The name the stored device has on the server: the one other apps give it, so that it
/// says nothing about this one or its user.
const NAME: &str = "Dehydrated device";

/// When the stored device is looked after.
#[derive(Debug, Clone, Copy)]
struct Times {
    /// After the start of a session, for the first look. With `spread` more at random:
    /// several devices of an account that wake together do not all replace it at once.
    start: Duration,
    spread: Duration,
    /// Between looks.
    look: Duration,
    /// How old a stored device gets.
    renew: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(20),
            spread: Duration::from_secs(40),
            look: Duration::from_secs(6 * 60 * 60),
            renew: Duration::from_secs(7 * 24 * 60 * 60),
        }
    }
}

/// Up to `limit`, at random.
fn up_to(limit: Duration) -> Duration {
    // Thirty-two random hexadecimal digits: random enough to be out of step, and the same
    // on both platforms.
    let id = TransactionId::new();
    let part = id
        .as_str()
        .get(..4)
        .and_then(|digits| u32::from_str_radix(digits, 16).ok())
        .unwrap_or_default();
    limit.saturating_mul(part) / 0x1_0000
}

/// Whom the news of an emptying is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tell {
    /// The user waits for messages, or asked: progress and the result.
    User,
    /// The user waited for messages earlier: as above, but another failure is not news.
    Success,
    /// The weekly renewal: nobody.
    Nobody,
}

/// Held by whatever changes the stored device ([`Catcher::lane`]).
type Lane = OwnedMutexGuard<()>;

/// What is left to do once the user has the recovery key that was just made. It stands in
/// line for the lane already: what the user asks for next comes after it.
pub(super) struct Rest {
    turn: Pin<Box<dyn Future<Output = Lane> + Send>>,
    what: Left,
}

enum Left {
    /// Recovery was set up anew: what an earlier one left of the feature goes.
    Clear,
    /// The feature's secret was seen to. `anew`: the key in it is a new one, and a stored
    /// device that opens with it takes the place of the one that nobody here can open.
    Settle { sealed: Sealed, anew: bool },
}

/// The feature's secret, seen to for the recovery key of now.
enum Sealed {
    /// `key` is in it, and only that recovery key opens it ([`Secret::mark`]).
    With {
        key: DehydratedDeviceKey,
        mark: String,
    },
    /// It was turned off meanwhile, and stays off.
    Off,
}

/// Why the feature's secret is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Write {
    /// The user turns the feature on.
    TurnOn,
    /// To be locked anew: not if the feature is off by now.
    IfOn,
}

/// What became of a stored device that was emptied to be replaced.
struct Refilled {
    /// The message keys it brought.
    keys: usize,
    place: Place,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Another one is there, made here or by another device of ours.
    Renewed,
    /// The server did not take the new one: the old one goes on catching.
    Kept,
    /// Somebody took it away meanwhile, and none is there: turned off, perhaps. None is
    /// made in this moment; if it is on after all, the next look makes one.
    Gone,
}

/// What the stored device was before a new recovery key is made.
pub(super) enum BeforeNewKey {
    /// The feature is off: nothing to do.
    Off,
    /// The key that opens the stored device, to be put under the new recovery key.
    Keep(DehydratedDeviceKey),
    /// No key here opens the stored device: it is replaced, and what it holds is lost.
    /// `holds`: one is there, so that there is something to lose.
    Lose { holds: bool },
}

/// The user turns it on, and somebody else turns it off in the same moment.
const OFF_MEANWHILE: &str = "It was turned off meanwhile, perhaps on another device. Nothing is \
                             caught now.";

/// The stored device was taken away while it was being emptied ([`Place::Gone`]).
const GONE: &str = "Nothing is caught now: the place for messages is gone from your homeserver. \
                    It may have been turned off on another device. Try again to turn it on.";

/// Everything the worker does with the stored device.
#[derive(Clone)]
pub(super) struct Catcher {
    client: Client,
    door: Door,
    crypto: CryptoHandle,
    events: crate::matrix::MatrixEventTx,
    /// Held by whatever changes the stored device.
    lane: Arc<Mutex<()>>,
    /// Held from the look at the account's secret to the writing of it, so that turning
    /// the feature off on this device never falls in between. Shorter than the lane, which
    /// turning off does not wait for.
    pen: Arc<Mutex<()>>,
    /// Asks the open popup to look again.
    refresh: Arc<Notify>,
    /// The account's secret changed somewhere.
    changed: Arc<Notify>,
    /// Tells the session loop that keys came: open rooms try again.
    imported: UnboundedSender<()>,
    limits: Limits,
    times: Times,
}

impl Catcher {
    pub(super) fn new(
        client: Client,
        door: Door,
        crypto: CryptoHandle,
        events: crate::matrix::MatrixEventTx,
        refresh: Arc<Notify>,
        imported: UnboundedSender<()>,
    ) -> Self {
        Self {
            client,
            door,
            crypto,
            events,
            lane: Arc::default(),
            pen: Arc::default(),
            refresh,
            changed: Arc::default(),
            imported,
            limits: Limits::default(),
            times: Times::default(),
        }
    }

    async fn lane(&self) -> Lane {
        self.lane.clone().lock_owned().await
    }

    /// Stands in line for the lane, without waiting for it: who comes first has it first.
    async fn rest(&self, what: Left) -> Rest {
        let mut turn: Pin<Box<dyn Future<Output = Lane> + Send>> =
            Box::pin(self.lane.clone().lock_owned());
        // (Asked once, it has its place in the line.)
        if let Poll::Ready(lane) = futures::poll!(turn.as_mut()) {
            turn = Box::pin(std::future::ready(lane));
        }
        Rest { turn, what }
    }

    // ----- small steps ----------------------------------------------------------------

    /// The stored device as the server has it now.
    async fn stored(&self) -> Result<Option<Stored>, Stopped> {
        let request = get_dehydrated_device::msc3814::Request::new();
        match rt::timeout(self.limits.request, self.client.send(request)).await {
            Err(_) => Err(Stopped::TooSlow),
            Ok(Ok(answer)) => Ok(Some(Stored {
                id: answer.device_id,
                data: answer.device_data,
            })),
            Ok(Err(err)) => match err.client_api_error_kind() {
                Some(ErrorKind::NotFound) => Ok(None),
                Some(ErrorKind::Unrecognized) => Err(Stopped::Unsupported),
                _ => Err(Stopped::failed("could not ask for the stored device", &err)),
            },
        }
    }

    /// Our copy of the key.
    async fn own_key(&self) -> Result<Option<DehydratedDeviceKey>, Stopped> {
        let Some(store) = self.crypto.open(&self.client) else {
            return Ok(None);
        };
        store
            .load_dehydrated_device_pickle_key()
            .await
            .map_err(|err| Stopped::failed("could not read a key", &err))
    }

    async fn keep_key(&self, key: &DehydratedDeviceKey) -> Result<(), Stopped> {
        let store = self.crypto.open(&self.client).ok_or(Stopped::Failed)?;
        let changes = Changes {
            dehydrated_device_pickle_key: Some(key.clone()),
            ..Changes::default()
        };
        store
            .save_changes(changes)
            .await
            .map_err(|err| Stopped::failed("could not keep a key", &err))
    }

    /// Our copy of the key, and what was noted, are let go.
    async fn forget(&self) -> Result<(), Stopped> {
        let store = self.crypto.open(&self.client).ok_or(Stopped::Failed)?;
        store
            .delete_dehydrated_device_pickle_key()
            .await
            .map_err(|err| Stopped::failed("could not let go of a key", &err))?;
        store
            .remove_custom_value(BOOK)
            .await
            .map_err(|err| Stopped::failed("could not let go of a note", &err))
    }

    async fn book(&self) -> Book {
        let Some(store) = self.crypto.open(&self.client) else {
            return Book::default();
        };
        store
            .get_custom_value(BOOK)
            .await
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Not being able to note it stops nothing: the stored device then counts as new.
    async fn note(&self, book: &Book) {
        let (Some(store), Ok(bytes)) = (self.crypto.open(&self.client), serde_json::to_vec(book))
        else {
            return;
        };
        if let Err(err) = store.set_custom_value(BOOK, bytes).await {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not note a stored device");
        }
    }

    /// Whether this device holds the account's self-signing key. It does not after the
    /// identity was made anew elsewhere: the SDK lets go of the keys of the one before.
    async fn signs(&self) -> bool {
        self.client
            .encryption()
            .cross_signing_status()
            .await
            .is_some_and(|status| status.has_self_signing)
    }

    /// Whether this device may put a stored device up: one that is not signed by the
    /// account's identity would be left out by everyone who writes to verified devices.
    /// Where only the signature of this device is missing, it is made now.
    ///
    /// Whoever asks has the lane. So the end of the write fence is not waited for here.
    async fn may_create(&self) -> Result<(), Stopped> {
        if !self.signs().await {
            return Err(Stopped::NotVerified);
        }
        let (once, limit) = (&[Duration::ZERO], self.limits.request);
        let is_signed = || {
            let signed = super::recovery::signed_here(&self.client, &self.door, once, limit);
            Box::pin(signed)
        };
        match self.door.unless_fenced(is_signed).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Stopped::NotVerified),
            Err(_) => Err(Stopped::Fenced),
        }
    }

    /// Whether the account's identity is known not to have signed this device: it was made
    /// anew elsewhere. (A device that only lacks the signing keys is still the account's, and
    /// so is one that has them and only lacks the signature.)
    async fn disowned(&self) -> bool {
        let encryption = self.client.encryption();
        let Some(user) = self.client.user_id() else {
            return false;
        };
        !self.signs().await
            && matches!(encryption.get_user_identity(user).await, Ok(Some(_)))
            && matches!(
                encryption.get_own_device().await,
                Ok(Some(device)) if !device.is_cross_signed_by_owner()
            )
    }

    /// Only for a stored device that is given up: turned off, or with nothing here that
    /// opens it. One that goes on is replaced ([`Self::create`]).
    async fn delete(&self) -> Result<(), Stopped> {
        let request = delete_dehydrated_device::msc3814::Request::new();
        match rt::timeout(self.limits.request, self.client.send(request)).await {
            Err(_) => Err(Stopped::TooSlow),
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => match err.client_api_error_kind() {
                Some(ErrorKind::NotFound | ErrorKind::Unrecognized) => Ok(()),
                _ => Err(Stopped::failed("could not delete the stored device", &err)),
            },
        }
    }

    /// Puts a new stored device up, in place of the one that is there. Only to be called
    /// where none is, or after that one was emptied to the end.
    async fn create(&self, key: &DehydratedDeviceKey) -> Result<(), Stopped> {
        self.may_create().await?;
        let devices = self.client.encryption().dehydrated_devices();
        let id = rt::timeout(self.limits.request, devices.create(Some(NAME), key))
            .await
            .map_err(|_| Stopped::TooSlow)?
            .map_err(|err| Stopped::failed("could not make a stored device", &err))?;
        let mut book = self.book().await;
        book.sees(id.as_str());
        self.note(&book).await;
        Ok(())
    }

    /// Writes the secret, `copies` and nothing else.
    async fn write_secret(&self, content: SecretEventContent) -> Result<(), Stopped> {
        let raw =
            Raw::new(&content).map_err(|err| Stopped::failed("could not write a secret", &err))?;
        rt::timeout(
            self.limits.request,
            self.client.account().set_account_data_raw(
                GlobalAccountDataEventType::from(secret_name()),
                raw.cast_unchecked(),
            ),
        )
        .await
        .map_err(|_| Stopped::TooSlow)?
        .map(|_| ())
        .map_err(|err| Stopped::failed("could not write a secret", &err))
    }

    /// Empties the secret: the feature is off for the account.
    async fn write_off(&self) -> Result<(), Stopped> {
        let _pen = self.pen.lock().await;
        self.write_secret(SecretEventContent::new(BTreeMap::new()))
            .await
    }

    fn tell(&self, news: Fetching) {
        let _ = self
            .events
            .send(MatrixEvent::Devices(DevicesEvent::Fetching(news)));
    }

    // ----- emptying and replacing -----------------------------------------------------

    async fn open(&self, stored: &Stored, key: &DehydratedDeviceKey) -> Result<Drain<'_>, Stopped> {
        let store = self.crypto.open(&self.client).ok_or(Stopped::Failed)?;
        Drain::open(&self.client, store, stored, key, self.limits).await
    }

    /// Empties what [`Self::open`] opened, tells how it goes, and has open rooms and the
    /// key backup take up what was found, also when it stopped half-way.
    async fn empty(&self, drain: &mut Drain<'_>, tell: Tell) -> Result<(), Stopped> {
        let before = drain.count().keys;
        let say = |count: drain::Count| {
            if tell != Tell::Nobody {
                self.tell(Fetching::Running {
                    events: count.events,
                    keys: count.keys,
                });
            }
        };
        say(drain.count());
        let mut said = Instant::now();
        let result = drain
            .run(|count| {
                // A server may answer in small pieces: not each is worth a new screen.
                if said.elapsed() >= Duration::from_millis(250) {
                    said = Instant::now();
                    say(count);
                }
            })
            .await;
        self.take_up(drain.count().keys.saturating_sub(before))
            .await;
        result
    }

    /// Keys were saved past the SDK: rooms that are open try again, and the key backup is
    /// woken (it looks for new keys after each sync too).
    async fn take_up(&self, keys: usize) {
        if keys == 0 {
            return;
        }
        let _ = self.imported.send(());
        let backups = self.client.encryption().backups();
        // The upload goes on by itself once it is started; it is not waited for.
        let _ = rt::timeout(Duration::from_secs(1), backups.wait_for_steady_state()).await;
    }

    /// The stored device is emptied with `key`, and a new one that opens with `new` takes
    /// its place; without one there, only that.
    ///
    /// `new` is either known to be the key in the account's secret, which the book then
    /// says ([`Book::secret`]), or it is `key`, and shows that by opening the device that
    /// is there (unless it is known not to be: [`Book::apart`]). The lane must be held.
    async fn refill(
        &self,
        _lane: &Lane,
        key: &DehydratedDeviceKey,
        new: &DehydratedDeviceKey,
        tell: Tell,
    ) -> Result<Refilled, Stopped> {
        let Some(stored) = self.stored().await? else {
            if !same(key, new) {
                // The one that only `key` opens is not there any more.
                return Ok(Refilled {
                    keys: 0,
                    place: Place::Gone,
                });
            }
            let secret = Secret::fetch(&self.client, self.limits.request).await?;
            if !secret.on() {
                return Err(Stopped::TurnedOff);
            }
            if !self.book().await.sure_of(&secret) {
                return Err(Stopped::Locked);
            }
            self.create(new).await?;
            return Ok(Refilled {
                keys: 0,
                place: Place::Renewed,
            });
        };
        let mut drain = self.open(&stored, key).await?;
        // Until it is through: a device that is closed meanwhile knows at its next start
        // that this is not done.
        let mut book = self.book().await;
        book.sees(stored.id.as_str());
        book.unfinished = true;
        self.note(&book).await;
        self.empty(&mut drain, tell).await?;
        // Whether a new one is wanted, and whether this device may make it.
        self.may_create().await?;
        let secret = Secret::fetch(&self.client, self.limits.request).await?;
        if !secret.on() {
            return Err(Stopped::TurnedOff);
        }
        // Another device of ours was faster, or just took it away: what it does goes on
        // without us.
        let there = self.stored().await?;
        if there.as_ref().map(|there| &there.id) != Some(&stored.id) {
            book.unfinished = false;
            let place = match there {
                Some(there) => {
                    book.sees(there.id.as_str());
                    Place::Renewed
                }
                None => Place::Gone,
            };
            self.note(&book).await;
            return Ok(Refilled {
                keys: drain.count().keys,
                place,
            });
        }
        if same(key, new) && book.apart {
            // The recovery key would not open a new one: this one stays until it was
            // entered here.
            book.unfinished = false;
            self.note(&book).await;
            return Err(Stopped::Locked);
        }
        // A last look right before it is replaced: what came in while we asked.
        self.empty(&mut drain, Tell::Nobody).await?;
        let keys = drain.count().keys;
        // What was opened of the old one is gone from memory before the new one is made.
        drop(drain);
        if same(key, new) {
            book.secret = secret.mark();
        }
        book.emptied();
        self.note(&book).await;
        // Not deleted first: if the server does not take the new one, this one goes on
        // catching, and is emptied and replaced at the next look.
        let made = self.create(new).await;
        if let Err(stopped) = made {
            tracing::warn!(why = ?stopped, "a stored device was emptied but not replaced");
        }
        Ok(Refilled {
            keys,
            place: if made.is_ok() {
                Place::Renewed
            } else {
                Place::Kept
            },
        })
    }

    /// [`Self::refill`] with its news for the user.
    async fn refill_and_tell(
        &self,
        lane: &Lane,
        key: &DehydratedDeviceKey,
        new: &DehydratedDeviceKey,
        tell: Tell,
    ) -> Result<Refilled, Stopped> {
        let result = self.refill(lane, key, new, tell).await;
        match result {
            Ok(Refilled { keys, .. }) if tell != Tell::Nobody => {
                self.tell(Fetching::Done { keys });
            }
            Err(stopped) if tell != Tell::Nobody => {
                self.tell(Fetching::Failed(
                    (tell == Tell::User).then(|| stopped.reason()),
                ));
            }
            Ok(_) | Err(_) => {}
        }
        self.refresh.notify_one();
        result
    }

    /// `key` is the one in the account's secret, as that was read or written with this
    /// `mark` ([`Secret::mark`]): it goes into the crypto store, and the book says so.
    async fn hold(&self, key: &DehydratedDeviceKey, mark: Option<String>) -> Result<(), Stopped> {
        self.keep_key(key).await?;
        let mut book = self.book().await;
        book.secret = mark;
        book.apart = false;
        book.undeleted = false;
        self.note(&book).await;
        Ok(())
    }

    /// The account's key takes over from `old`, our copy of before, which alone opens the
    /// stored device: that one is emptied and replaced, and `old` let go once the new one
    /// is there.
    async fn take_over(
        &self,
        lane: &Lane,
        old: &DehydratedDeviceKey,
        key: &DehydratedDeviceKey,
        mark: Option<String>,
        tell: Tell,
    ) -> Result<Refilled, Stopped> {
        let mut book = self.book().await;
        book.apart = true;
        book.undeleted = false;
        self.note(&book).await;
        let refilled = self.refill_and_tell(lane, old, key, tell).await?;
        if refilled.place == Place::Renewed {
            self.hold(key, mark).await?;
        }
        Ok(refilled)
    }

    // ----- what the user asks for -----------------------------------------------------

    /// How it is on the server now, for the popup.
    pub(super) async fn state(&self) -> Catching {
        let stored = match self.stored().await {
            Ok(stored) => stored,
            Err(why) => return Catching::not_known(why),
        };
        let secret = match Secret::fetch(&self.client, self.limits.request).await {
            Ok(secret) => secret,
            Err(why) => return Catching::not_known(why),
        };
        if !secret.on() {
            return Catching::Off;
        }
        let book = self.book().await;
        let key = match (self.own_key().await, &stored) {
            (Ok(Some(key)), Some(stored)) => !book.apart && self.open(stored, &key).await.is_ok(),
            (Ok(Some(_)), None) => book.sure_of(&secret),
            (Ok(None) | Err(_), _) => false,
        };
        Catching::On {
            unfinished: book.unfinished
                && stored
                    .as_ref()
                    .is_some_and(|stored| book.device.as_deref() == Some(stored.id.as_str())),
            stored: stored.is_some(),
            key,
            current: secret.current(),
        }
    }

    /// Whether what is sent after a logout is caught, and opens with the recovery key of
    /// now, as far as that shows without it: for the question before a logout, which says
    /// nothing where there is a doubt.
    pub(super) async fn catches(&self) -> bool {
        let Ok(secret) = Secret::fetch(&self.client, self.limits.request).await else {
            return false;
        };
        let book = self.book().await;
        if !secret.on() || !secret.current() || book.apart {
            return false;
        }
        let Ok(Some(stored)) = self.stored().await else {
            return false;
        };
        if self.unsigned(&stored).await {
            return false;
        }
        match self.own_key().await {
            // Ours is the account's as a rule: what it does not open is in doubt.
            Ok(Some(key)) => self.open(&stored, &key).await.is_ok(),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    pub(super) async fn handle(&self, command: CatchCmd) -> CatchOutcome {
        let outcome = match command {
            CatchCmd::On { key, may_lose } => self.turn_on(key, may_lose).await,
            CatchCmd::Off => self.turn_off().await,
            CatchCmd::Again => self.again().await,
        };
        self.refresh.notify_one();
        outcome
    }

    /// Turns it on, or takes it up on this device. The recovery key is only used, never
    /// kept.
    async fn turn_on(&self, recovery_key: RecoveryKey, may_lose: bool) -> CatchOutcome {
        const FAILED: &str = "Could not turn it on: the homeserver or this device's store \
                              reported an error. Try again.";
        let failed = |why: Stopped| {
            if matches!(why, Stopped::Unreached) {
                CatchOutcome::Failed(format!(
                    "Could not turn it on: {}. Try again later.",
                    why.reason()
                ))
            } else {
                CatchOutcome::failed(FAILED)
            }
        };
        let lane = self.lane().await;
        // Everything that can say no comes before anything is written.
        let stored = match self.stored().await {
            Ok(stored) => stored,
            Err(Stopped::Unsupported) => {
                return CatchOutcome::failed("Your homeserver does not support it.");
            }
            Err(why) => return failed(why),
        };
        match self.may_create().await {
            Ok(()) => {}
            Err(Stopped::Fenced) => {
                return CatchOutcome::failed("Could not turn it on: another tab is in use.");
            }
            Err(_) => {
                return CatchOutcome::failed(
                    "Only a verified device can turn it on. Verify this one first.",
                );
            }
        }
        let store = match self.secret_store(&recovery_key).await {
            Ok(store) => store,
            Err(outcome) => return outcome,
        };
        let Some((id, storage)) = super::recovery::open_new_key(&self.client, &recovery_key).await
        else {
            return CatchOutcome::failed(FAILED);
        };
        let secret = match Secret::fetch(&self.client, self.limits.request).await {
            Ok(secret) => secret,
            Err(why) => return failed(why),
        };
        let account_key = secret.open(&id, &storage);
        let own_key = self.own_key().await.ok().flatten();
        let opens = async |key: &Option<DehydratedDeviceKey>| match (key, &stored) {
            (Some(key), Some(stored)) => self.open(stored, key).await.is_ok(),
            _ => false,
        };
        let account_key_opens = opens(&account_key).await;
        let own_key_opens = !account_key_opens && opens(&own_key).await;
        let lost = stored.is_some() && !account_key_opens && !own_key_opens;
        if lost && !may_lose {
            return CatchOutcome::Loses(recovery_key);
        }
        // The secret comes first: a stored device whose key is nowhere would catch
        // messages nobody can fetch.
        let own_key = own_key.filter(|_| own_key_opens);
        let (key, mark, old_key) = match (account_key, own_key) {
            // Our copy alone opens the stored device that is there: kept until that one is
            // empty.
            (Some(key), own_key) => (key, secret.mark_of(&id), own_key),
            (None, own_key) => {
                let sealed = match own_key {
                    // The account has no secret that opens with this recovery key: another
                    // app made a new recovery key and left the secret behind, or a turning
                    // off did not get to its end. Our copy becomes the account's.
                    Some(key) => self.lock_with(&id, &storage, key, Write::TurnOn).await,
                    None => self.new_key(&store, &id, &storage, Write::TurnOn).await,
                };
                match sealed {
                    Some(Sealed::With { key, mark }) => (key, Some(mark), None),
                    Some(Sealed::Off) => return CatchOutcome::failed(OFF_MEANWHILE),
                    None => return CatchOutcome::failed(FAILED),
                }
            }
        };
        drop(store);
        let half_way = |stopped: Stopped| {
            CatchOutcome::Failed(if stored.is_some() && !lost {
                format!(
                    "It is on for your account, but what waits there could not be fetched: {}.",
                    stopped.reason()
                )
            } else {
                format!(
                    "It is on for your account, but the place for messages could not be made: \
                     {}. Try again.",
                    stopped.reason()
                )
            })
        };
        if old_key.is_none()
            && let Err(stopped) = self.hold(&key, mark.clone()).await
        {
            return half_way(stopped);
        }
        // Asked for and answered above: what it holds is given up.
        if lost && let Err(stopped) = self.delete().await {
            return half_way(stopped);
        }
        let tell = if stored.is_some() && !lost {
            Tell::User
        } else {
            Tell::Nobody
        };
        let result = match &old_key {
            Some(old) => self.take_over(&lane, old, &key, mark, tell).await,
            None => self.refill_and_tell(&lane, &key, &key, tell).await,
        };
        match result.map(|refilled| refilled.place) {
            Ok(Place::Gone) => CatchOutcome::failed(GONE),
            // What waited was fetched, but what is there still opens with this device's key
            // alone.
            Ok(Place::Kept) if old_key.is_some() => CatchOutcome::failed(
                "It is on for your account, but the homeserver did not take the new place for \
                 messages. Try again.",
            ),
            Ok(Place::Renewed | Place::Kept) => CatchOutcome::On,
            Err(Stopped::TurnedOff) => CatchOutcome::failed(OFF_MEANWHILE),
            Err(stopped) => half_way(stopped),
        }
    }

    async fn secret_store(&self, recovery_key: &RecoveryKey) -> Result<SecretStore, CatchOutcome> {
        use matrix_sdk::encryption::secret_storage::SecretStorageError;
        let storage = self.client.encryption().secret_storage();
        let opened = rt::timeout(
            self.limits.request,
            storage.open_secret_store(recovery_key.as_str().trim()),
        )
        .await;
        match opened {
            Ok(Ok(store)) => Ok(store),
            Ok(Err(SecretStorageError::SecretStorageKey(_))) => Err(CatchOutcome::WrongKey),
            Ok(Err(SecretStorageError::MissingKeyInfo { .. })) => Err(CatchOutcome::failed(
                "Set up recovery first: without it nothing opens the messages again.",
            )),
            Ok(Err(err)) => {
                let why = Stopped::failed("could not open the account's secrets", &err);
                Err(if why == Stopped::Unreached {
                    CatchOutcome::Failed(format!(
                        "Could not open your account's secrets: {}. Try again later.",
                        why.reason()
                    ))
                } else {
                    CatchOutcome::failed("Could not open your account's secrets.")
                })
            }
            Err(_) => Err(CatchOutcome::failed(
                "Could not open your account's secrets: the server did not answer in time.",
            )),
        }
    }

    /// Makes a new key, puts it into the account's secrets under the recovery key alone,
    /// and keeps a copy here. The SDK also gives it to the account's other verified
    /// devices. `None` if that failed.
    async fn new_key(
        &self,
        store: &SecretStore,
        id: &str,
        storage: &SecretStorageKey,
        write: Write,
    ) -> Option<Sealed> {
        let _pen = self.pen.lock().await;
        if write == Write::IfOn && self.is_off().await? {
            return Some(Sealed::Off);
        }
        let devices = self.client.encryption().dehydrated_devices();
        // The secret, and a message to each of our devices.
        let budget = self.limits.request.saturating_mul(2);
        let key = match rt::timeout(budget, devices.reset_key(store)).await {
            Ok(Ok(key)) => key,
            Ok(Err(err)) => {
                Stopped::failed("could not make a key", &err);
                return None;
            }
            Err(_) => return None,
        };
        // The SDK leaves the copies for other recovery keys where they are. An old one must
        // not open the secret any more; read back and opened first, so that nothing is
        // taken off on trust.
        let mut secret = Secret::fetch(&self.client, self.limits.request)
            .await
            .ok()?;
        if secret.copies.is_empty() {
            return Some(Sealed::Off);
        }
        let mark = secret
            .open(id, storage)
            .filter(|there| same(there, &key))
            .and_then(|_| secret.mark_of(id));
        let Some(mark) = mark else {
            tracing::warn!("a secret could not be read back");
            return None;
        };
        if secret.copies.len() > 1 {
            secret.copies.retain(|other, _| other == id);
            self.write_secret(SecretEventContent::new(secret.copies))
                .await
                .ok()?;
        }
        Some(Sealed::With { key, mark })
    }

    /// Writes `key` into the account's secrets under the storage key `id`, in place of
    /// every other copy: from then on no earlier recovery key opens it. All in one request,
    /// which the server takes whole or not at all. `None` if that failed.
    async fn lock_with(
        &self,
        id: &str,
        storage: &SecretStorageKey,
        key: DehydratedDeviceKey,
        write: Write,
    ) -> Option<Sealed> {
        let plain = Zeroizing::new(key.to_base64());
        let locked = storage.encrypt(plain.as_bytes().to_vec(), &secret_name());
        let copy = Raw::new(&locked).ok()?.cast_unchecked();
        let new = Secret {
            default_key: None,
            copies: BTreeMap::from([(id.to_owned(), copy)]),
        };
        // The other copies go with this one's coming: it is opened before, not on trust.
        if !new
            .open(id, storage)
            .is_some_and(|there| same(&there, &key))
        {
            tracing::warn!("a secret could not be locked");
            return None;
        }
        let mark = new.mark_of(id)?;
        let _pen = self.pen.lock().await;
        if write == Write::IfOn && self.is_off().await? {
            return Some(Sealed::Off);
        }
        self.write_secret(SecretEventContent::new(new.copies))
            .await
            .ok()?;
        Some(Sealed::With { key, mark })
    }

    /// Whether the feature is off for the account now; `None` if the server did not say.
    async fn is_off(&self) -> Option<bool> {
        let secret = Secret::fetch(&self.client, self.limits.request)
            .await
            .ok()?;
        Some(secret.copies.is_empty())
    }

    /// Turns it off for the account. The secret goes first: from then on no device makes a
    /// new stored device. Then the stored device goes, after a last look into it, and
    /// our copy of the key at the end.
    async fn turn_off(&self) -> CatchOutcome {
        // Not in the lane: a long emptying that runs hears of it before it makes a new
        // stored device.
        if self.write_off().await.is_err() {
            return CatchOutcome::failed("Could not turn it off. Nothing was changed.");
        }
        let _lane = self.lane().await;
        // Noted before it is tried, so that an app that is closed in between goes on with it
        // at its next start. The note goes with the rest of the book.
        let mut book = self.book().await;
        book.undeleted = true;
        self.note(&book).await;
        match self.clear_away(true).await {
            Ok(()) => CatchOutcome::Off,
            Err(Stopped::TurnedOn) => {
                book.undeleted = false;
                self.note(&book).await;
                CatchOutcome::failed(
                    "It was turned off, but another device of yours turned it on again.",
                )
            }
            Err(_) => CatchOutcome::failed(
                "It is off, but the place for messages could not be deleted yet. It is tried \
                 again while this device is logged in.",
            ),
        }
    }

    /// The feature is off: what is left of it goes. `asked`: the user turned it off here,
    /// so that the stored device goes whatever it holds; when it was turned off elsewhere
    /// it only goes once it is empty. [`Stopped::TurnedOn`] if it is not off any more.
    async fn clear_away(&self, asked: bool) -> Result<(), Stopped> {
        let own_key = self.own_key().await?;
        let stored = match self.stored().await {
            Ok(stored) => stored,
            Err(Stopped::Unsupported) => None,
            Err(stopped) => return Err(stopped),
        };
        if let Some(stored) = stored {
            // Even now it can hold what no device has.
            let emptied = match own_key {
                Some(key) => match self.open(&stored, &key).await {
                    Ok(mut drain) => self.empty(&mut drain, Tell::Nobody).await,
                    Err(stopped) => Err(stopped),
                },
                None => Err(Stopped::Locked),
            };
            let goes = match emptied {
                Ok(()) => true,
                Err(Stopped::Locked | Stopped::Endless) if asked => true,
                // Another key than ours: somebody else's, made since.
                Err(Stopped::Locked) => false,
                Err(stopped) => return Err(stopped),
            };
            if goes {
                // The server deletes whichever is there. Whoever turned it on again since
                // wrote the secret first, and then put a new one up: that one stays.
                let secret = Secret::fetch(&self.client, self.limits.request).await?;
                if !secret.copies.is_empty() {
                    return Err(Stopped::TurnedOn);
                }
                self.delete().await?;
            }
        }
        self.forget().await
    }

    /// Tries again by hand, with the key kept here.
    async fn again(&self) -> CatchOutcome {
        let lane = self.lane().await;
        let key = match self.own_key().await {
            Ok(Some(key)) => key,
            Ok(None) => {
                return CatchOutcome::failed("This device needs the recovery key to go on.");
            }
            Err(_) => return CatchOutcome::failed("Could not read this device's keys."),
        };
        match self.refill_and_tell(&lane, &key, &key, Tell::User).await {
            Ok(refilled) if refilled.place == Place::Gone => CatchOutcome::failed(GONE),
            Ok(_) => CatchOutcome::On,
            Err(stopped) => CatchOutcome::Failed(format!(
                "Could not fetch what waits there: {}.",
                stopped.reason()
            )),
        }
    }

    // ----- with recovery ----------------------------------------------------------------

    /// The recovery key was entered on this device: if the account has the feature on, what
    /// was caught is fetched, and a new stored device is made. Nothing happens on an
    /// account without.
    pub(super) async fn after_recovery(&self, recovery_key: &RecoveryKey) {
        let lane = self.lane().await;
        let Ok(secret) = Secret::fetch(&self.client, self.limits.request).await else {
            return;
        };
        if !secret.current() {
            return;
        }
        let Some((id, storage)) = super::recovery::open_new_key(&self.client, recovery_key).await
        else {
            return;
        };
        let Some(key) = secret.open(&id, &storage) else {
            tracing::warn!("the key of the stored device could not be read");
            self.tell(Fetching::Failed(Some(Stopped::Failed.reason())));
            return;
        };
        let mark = secret.mark_of(&id);
        drop(storage);
        if let Some(old) = self.alone_opens(&key).await {
            let _ = self.take_over(&lane, &old, &key, mark, Tell::User).await;
            return;
        }
        // Kept before it is used: with it, a fetch that fails is tried again by itself.
        if self.hold(&key, mark).await.is_err() {
            tracing::warn!("a stored device can only be emptied now");
        }
        let _ = self.refill_and_tell(&lane, &key, &key, Tell::User).await;
    }

    /// Our copy of the key, where it opens the stored device and `key`, the account's,
    /// does not.
    async fn alone_opens(&self, key: &DehydratedDeviceKey) -> Option<DehydratedDeviceKey> {
        let own_key = self.own_key().await.ok().flatten()?;
        let stored = self.stored().await.ok().flatten()?;
        let alone =
            self.open(&stored, key).await.is_err() && self.open(&stored, &own_key).await.is_ok();
        alone.then_some(own_key)
    }

    /// Recovery was set up anew. What an earlier recovery left of the feature goes: it was
    /// off with that recovery, and is not on again by itself. To be asked before the user
    /// has the key, and finished ([`Self::finish`]) after.
    pub(super) async fn after_set_up(&self) -> Rest {
        self.rest(Left::Clear).await
    }

    /// What [`Self::after_set_up`] and [`Self::after_new_key`] left to do. It can take long
    /// (what waits is fetched first, each request has its own time limit), so nobody waits
    /// for it.
    pub(super) async fn finish(&self, rest: Rest) {
        let lane = rest.turn.await;
        let done = match rest.what {
            Left::Clear => self.clear_leftovers().await,
            Left::Settle { sealed, anew } => self.settle(&lane, sealed, anew).await,
        };
        if let Err(stopped) = done {
            tracing::warn!(why = ?stopped, "what follows a new recovery key was not done");
        }
        self.refresh.notify_one();
    }

    async fn clear_leftovers(&self) -> Result<(), Stopped> {
        let left = Secret::fetch(&self.client, self.limits.request).await?;
        if left.copies.is_empty() {
            return Ok(());
        }
        self.write_off().await?;
        self.clear_away(false).await
    }

    /// What a new recovery key means for the stored device, asked before one is made.
    pub(super) async fn before_new_key(&self) -> Result<BeforeNewKey, &'static str> {
        const FAILED: &str = "Could not ask whether messages are being caught for you. No new \
                              recovery key was made.";
        let secret = Secret::fetch(&self.client, self.limits.request)
            .await
            .map_err(|_| FAILED)?;
        if secret.copies.is_empty() {
            return Ok(BeforeNewKey::Off);
        }
        let stored = match self.stored().await {
            Ok(stored) => stored,
            // A secret from another homeserver software's time: nothing is caught.
            Err(Stopped::Unsupported) => None,
            Err(_) => return Err(FAILED),
        };
        let own_key = self.own_key().await.map_err(|_| FAILED)?;
        Ok(match (own_key, stored) {
            (Some(key), None) if self.book().await.sure_of(&secret) => BeforeNewKey::Keep(key),
            (Some(key), Some(stored)) if self.open(&stored, &key).await.is_ok() => {
                BeforeNewKey::Keep(key)
            }
            (_, stored) => BeforeNewKey::Lose {
                holds: stored.is_some(),
            },
        })
    }

    /// A new recovery key was made: from now on it, and only it, opens the feature's
    /// secret. True if nothing is left that the old one opens. The user does not have the
    /// key yet, so only the secret is seen to here, a few requests with the time limit of
    /// one. (No need for the lane: the key in the secret, which a renewal under way uses,
    /// stays the same, or opened nothing.) The rest is to be finished ([`Self::finish`])
    /// after.
    pub(super) async fn after_new_key(
        &self,
        recovery_key: &RecoveryKey,
        before: BeforeNewKey,
    ) -> (bool, Option<Rest>) {
        if matches!(before, BeforeNewKey::Off) {
            return (true, None);
        }
        // Not in time, the popup says that the recovery key does not open it, and entering
        // that one puts it right.
        let anew = matches!(before, BeforeNewKey::Lose { .. });
        let locked = self.lock_anew(recovery_key, before);
        match rt::timeout(self.limits.request, locked).await {
            Ok(Some(sealed)) => {
                let rest = self.rest(Left::Settle { sealed, anew }).await;
                (true, Some(rest))
            }
            Ok(None) | Err(_) => (false, None),
        }
    }

    /// Puts the feature's secret under the new recovery key alone, unless the feature was
    /// turned off since the user asked for that key: it stays off, and nothing is written.
    async fn lock_anew(&self, recovery_key: &RecoveryKey, before: BeforeNewKey) -> Option<Sealed> {
        let (id, storage) = super::recovery::open_new_key(&self.client, recovery_key).await?;
        match before {
            BeforeNewKey::Off => None,
            BeforeNewKey::Keep(key) => self.lock_with(&id, &storage, key, Write::IfOn).await,
            BeforeNewKey::Lose { .. } => {
                let store = self.secret_store(recovery_key).await.ok()?;
                self.new_key(&store, &id, &storage, Write::IfOn).await
            }
        }
    }

    /// What comes after [`Self::lock_anew`], in the lane. The secret is looked at once
    /// more: what is there now decides, not what was there when it was written.
    ///
    /// One case stays open. Account data cannot be written on a condition: where another
    /// device turns the feature off after our last look at the secret and before our
    /// writing of it arrives, that is written over, and nothing shows it afterwards. The
    /// feature is on again then, says so on every device, and can be turned off again.
    /// That takes hitting one request, or two of the SDK's for a key made anew. (On this
    /// device [`Self::pen`] keeps the two apart.)
    async fn settle(&self, lane: &Lane, sealed: Sealed, anew: bool) -> Result<(), Stopped> {
        let secret = Secret::fetch(&self.client, self.limits.request).await?;
        if secret.copies.is_empty() {
            return self.clear_away(false).await;
        }
        let Sealed::With { key, mark } = sealed else {
            // Turned off, and on again since: that is the other device's.
            return Ok(());
        };
        if secret.mark().as_ref() != Some(&mark) {
            // Somebody wrote it since. Whether our copy of the key still fits, the next
            // look finds out like after any other change.
            return Ok(());
        }
        self.hold(&key, Some(mark)).await?;
        if !anew {
            return Ok(());
        }
        // The user agreed to losing what nobody here can open. If this fails the popup says
        // that the stored device does not open, or is missing.
        self.delete().await?;
        match self.refill(lane, &key, &key, Tell::Nobody).await {
            Err(Stopped::TurnedOff) => self.clear_away(false).await,
            done => done.map(|_| ()),
        }
    }

    // ----- by itself --------------------------------------------------------------------

    /// Hears of changes to the account's secrets, made on any device: they come with the
    /// sync. Watched while the returned guard lives.
    pub(super) fn listen(&self) -> EventHandlerDropGuard {
        let changed = self.changed.clone();
        let refresh = self.refresh.clone();
        let handle = self
            .client
            .add_event_handler(move |event: Raw<AnyGlobalAccountDataEvent>| {
                let ours = matches!(
                    event.get_field::<String>("type"),
                    Ok(Some(kind)) if kind == DEHYDRATION_KEY_SECRET_NAME
                        || kind == "m.secret_storage.default_key"
                );
                if ours {
                    changed.notify_one();
                    refresh.notify_one();
                }
                async {}
            });
        self.client.event_handler_drop_guard(handle)
    }

    /// Looks after the stored device for as long as the session lasts. Costs nothing on a
    /// device that has no key for it (and nothing left to delete): no request is made.
    pub(super) async fn look_after(self) {
        rt::sleep(self.times.start + up_to(self.times.spread)).await;
        loop {
            match self.look().await {
                Ok(()) => {}
                // The next look is hours away.
                Err(Stopped::Fenced) => {
                    self.door.while_fenced().await;
                    continue;
                }
                Err(stopped) => {
                    tracing::debug!(why = ?stopped, "the stored device was not looked after");
                }
            }
            // Out of step with the account's other devices, which hear of a change at the
            // same moment.
            let pause = up_to(self.times.spread);
            tokio::select! {
                () = rt::sleep(self.times.look + pause) => {}
                () = self.changed.notified() => rt::sleep(pause).await,
            }
        }
    }

    /// One look: turned off elsewhere, gone, too old, or not emptied yet?
    async fn look(&self) -> Result<(), Stopped> {
        let lane = self.lane().await;
        let own_key = self.own_key().await?;
        let mut book = self.book().await;
        if own_key.is_none() && !book.undeleted {
            return Ok(());
        }
        let secret = Secret::fetch(&self.client, self.limits.request).await?;
        if book.undeleted && !secret.copies.is_empty() {
            // Turned on again since, on another device: what is there now is not what was
            // to be deleted.
            book.undeleted = false;
            self.note(&book).await;
            if own_key.is_none() {
                return Ok(());
            }
        }
        // Another app turned it or recovery off; or it made the account's identity anew,
        // which leaves this device unsigned and the secret under a recovery key of before:
        // nobody can fetch what is caught any more. The second only counts with the first:
        // for a moment every new recovery key leaves the secret behind, until the app that
        // made it has written the secrets again.
        if !secret.on() || (!secret.current() && self.disowned().await) {
            if !secret.copies.is_empty() {
                self.write_off().await?;
            }
            self.clear_away(book.undeleted).await?;
            self.refresh.notify_one();
            return Ok(());
        }
        let Some(key) = own_key else {
            return Ok(());
        };
        // Not ours to renew until this device is verified (again).
        self.may_create().await?;
        let unfinished = book.unfinished;
        let due = match self.stored().await? {
            None => true,
            Some(stored) if book.device.as_deref() == Some(stored.id.as_str()) => {
                // (A clock that was set back says nothing about its age: renewed.)
                let old = now()
                    .checked_sub(book.since)
                    .is_none_or(|age| age >= self.renew_after());
                unfinished || old || self.unsigned(&stored).await
            }
            // Younger than the one we knew, whoever made it: left alone, and its age
            // counted from here.
            Some(stored) => {
                book.sees(stored.id.as_str());
                self.note(&book).await;
                false
            }
        };
        if !due {
            return Ok(());
        }
        // After a fetch that failed the user still waits for messages; a renewal is
        // nobody's news.
        let tell = if unfinished {
            Tell::Success
        } else {
            Tell::Nobody
        };
        self.refill_and_tell(&lane, &key, &key, tell)
            .await
            .map(|_| ())
    }

    fn renew_after(&self) -> u64 {
        u64::try_from(self.times.renew.as_millis()).unwrap_or(u64::MAX)
    }

    /// Whether the stored device is known not to be signed by the account's identity (the
    /// identity was made anew since): those who write to verified devices leave it out.
    async fn unsigned(&self, stored: &Stored) -> bool {
        let Some(user) = self.client.user_id() else {
            return false;
        };
        matches!(
            self.client.encryption().get_device(user, &stored.id).await,
            Ok(Some(device)) if !device.is_cross_signed_by_owner()
        )
    }
}
