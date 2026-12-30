//! Device verification (emoji comparison) and the encryption status of this device.
//!
//! The worker owns every SDK object here. The UI sees plain data: [`Security`] whenever
//! the status changes, and a [`VerifyUpdate`] whenever a running verification moves on.
//! One verification runs at a time; each gets a number (`flow`) that the UI quotes back.

mod elsewhere;
mod late;
#[cfg(all(test, not(target_family = "wasm")))]
mod own;

use std::collections::{BTreeMap, VecDeque};
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{Stream, StreamExt, pin_mut};
use matrix_sdk::config::RequestConfig;
use matrix_sdk::encryption::VerificationState;
use matrix_sdk::encryption::backups::BackupState;
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::encryption::verification::{
    SasState, SasVerification, Verification, VerificationRequest, VerificationRequestState,
};
use matrix_sdk::event_handler::{EventHandlerHandle, RawEvent};
use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Request as SendToDevice;
use matrix_sdk::ruma::encryption::CrossSigningKey;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::room::encrypted::{
    EncryptedEventScheme, OriginalSyncRoomEncryptedEvent, RoomEncryptedEventContent,
};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::{MessageType, OriginalSyncRoomMessageEvent};
use matrix_sdk::ruma::events::secret::send::ToDeviceSecretSendEvent;
use matrix_sdk::ruma::events::{
    AnyMessageLikeEvent, AnySyncMessageLikeEvent, AnyToDeviceEventContent, MessageLikeEvent,
    MessageLikeEventType, ToDeviceEventType,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::to_device::DeviceIdOrAllDevices;
use matrix_sdk::ruma::{
    DeviceId, MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedUserId, TransactionId, UserId,
};
use matrix_sdk::{Client, Room, SendOutsideWasm};
use matrix_sdk_base::crypto::types::MasterPubkey;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::answer::{Missed, afterwards, caught, caught_within};
use super::crypto_handle::CryptoHandle;
use super::direct::{Door, Unsaid};
use super::on_server::{self, NoState};
use super::own_keys::{self, OwnKeys};
use super::own_lists::{DirectChats, NotChanged};
use super::recovery::{NotPublished, publish};
use super::requests::{self, BOTH_TRIES, MANY_REQUESTS};
use super::{MatrixEvent, RecoveryStatus, Secret, recovery_status};
use crate::logsafe::Why;
use crate::matrix::answer::Listener as _;
use crate::rt::{self, JoinHandle, JoinSet};
use crate::text::sanitize_line;
use crate::time::Instant;
use elsewhere::Elsewhere;

// ----- what the UI sees ---------------------------------------------------------------

/// Whether this device is trusted by the account's own cross-signing identity, which counts
/// once this device knows that identity for sure: compared with a device that does, or with
/// its private key here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceTrust {
    #[default]
    Unknown,
    Verified,
    Unverified,
}

/// The account's cross-signing identity, which verified devices are signed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Identity {
    #[default]
    Unknown,
    /// The account has never set up cross-signing.
    Missing,
    Present,
}

/// The server-side backup of message keys, as far as this device takes part in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackupStatus {
    /// Not in use on this device (there may or may not be one on the server).
    #[default]
    Inactive,
    /// Being created, resumed or switched on.
    Enabling,
    /// Keys are being downloaded from the backup.
    Downloading,
    Enabled,
    Disabling,
}

/// The encryption status of this device. Sent whenever any part of it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Security {
    pub device: DeviceTrust,
    pub identity: Identity,
    /// The account's identity is another one than this device had verified, and that was
    /// not verified since: it was reset, by the user or by somebody else. Never on a device
    /// that has not verified any yet, nor where the one before was made here and is not known
    /// to have reached the server ([`UNPUBLISHED`]). A store that an earlier matrix-rat left
    /// in that state has no such note: there, another app may have made the first identity
    /// the account ever had.
    pub replaced: bool,
    /// This device holds the private self-signing and user-signing keys, so it can
    /// verify others. (The master key is not needed for that.)
    pub signing_keys: bool,
    /// This device holds the private master key too: with all three, it can set up
    /// recovery (which stores them).
    pub master_key: bool,
    /// Another of the user's devices is cross-signed, so there is something to verify
    /// this one with.
    pub other_devices: bool,
    /// The account's devices that take part in encryption, this one included.
    pub devices: usize,
    pub recovery: RecoveryStatus,
    pub backup: BackupStatus,
    /// Whether others can encrypt for this device ([`super::own_keys`]).
    pub own_keys: OwnKeys,
}

impl Default for Security {
    fn default() -> Self {
        Self {
            device: DeviceTrust::Unknown,
            identity: Identity::Unknown,
            replaced: false,
            signing_keys: false,
            master_key: false,
            other_devices: false,
            devices: 0,
            recovery: RecoveryStatus::Unknown,
            backup: BackupStatus::Inactive,
            own_keys: OwnKeys::There,
        }
    }
}

/// One of the seven pictures of an emoji comparison.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub struct SasEmoji {
    pub symbol: String,
    pub name: String,
}

/// Outside tests: what a comparison showed is not for a log.
#[cfg(not(test))]
impl std::fmt::Debug for SasEmoji {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SasEmoji")
    }
}

/// The other side of a verification that all of the user's other devices are asked for.
const OTHER_DEVICES: &str = "your other devices";

/// Where a verification stands.
#[derive(Clone, PartialEq, Eq)]
pub enum VerifyStage {
    /// The other side asks to verify; accept or decline.
    Requested,
    /// The person to verify has yet to accept the invitation to the direct chat: they are
    /// asked there once they are in it.
    Invited,
    /// We asked; nobody has answered yet.
    Waiting,
    /// Both sides agreed; the other side is expected to begin the comparison.
    Ready,
    /// The comparison is being set up.
    Starting,
    /// Compare these with what the other side shows.
    Compare {
        /// Empty if the other side cannot show emoji; then the numbers are compared.
        emoji: Vec<SasEmoji>,
        decimals: (u16, u16, u16),
    },
    /// We said they match; the other side has not yet.
    Confirmed,
    /// Both sides did, and a signature is on its way. Ours on the other person, to the server:
    /// only there it lasts, the SDK holds it in memory until it is sent. Or that of the
    /// account's other device on this one.
    Saving,
    /// What was to be verified is: this device knows the account's own identity for sure and
    /// is signed by it, or trusts the other device or person.
    Done,
    /// This device knows the account's identity for sure since the comparison, but the other
    /// device has not signed it: nobody else counts it as verified. It may still do that
    /// (it may have lost its connection just then); [`Done`](Self::Done) follows if it does.
    Unsigned,
    /// Between two devices of the account: the comparison went well, but it did not verify
    /// what it was for. This device still does not know the account's identity for sure
    /// (the other one is not verified itself, or the identity is a new one), or it does not
    /// know the other device any more.
    Unconfirmed,
    /// Ended without success; `reason` is ready to show.
    Cancelled { reason: String },
}

impl VerifyStage {
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::Unsigned | Self::Unconfirmed | Self::Cancelled { .. }
        )
    }
}

/// Hand-written: the reason for a cancellation can be the other side's own words.
impl std::fmt::Debug for VerifyStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Requested => f.write_str("Requested"),
            Self::Invited => f.write_str("Invited"),
            Self::Waiting => f.write_str("Waiting"),
            Self::Ready => f.write_str("Ready"),
            Self::Starting => f.write_str("Starting"),
            Self::Compare { emoji, .. } => write!(f, "Compare({} emoji)", emoji.len()),
            Self::Confirmed => f.write_str("Confirmed"),
            Self::Saving => f.write_str("Saving"),
            Self::Done => f.write_str("Done"),
            Self::Unsigned => f.write_str("Unsigned"),
            Self::Unconfirmed => f.write_str("Unconfirmed"),
            Self::Cancelled { .. } => f.write_str("Cancelled"),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct VerifyUpdate {
    pub flow: u64,
    /// The other side, ready to show: a device name or a user id.
    pub peer: String,
    /// The other side is another device of this account.
    pub own: bool,
    /// We asked `peer`, that device alone, and not all the others of the account.
    pub one_device: bool,
    /// This device is the one that gets verified: it was not verified yet when the
    /// verification began, or it lacked the signing keys. Otherwise it vouches for the
    /// other side.
    pub this_device: bool,
    /// This device trusts the other side's device already (as last seen).
    pub peer_verified: bool,
    pub stage: VerifyStage,
}

/// Hand-written: the other side is named by a device name or a user id.
impl std::fmt::Debug for VerifyUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifyUpdate")
            .field("flow", &self.flow)
            .field("own", &self.own)
            .field("one_device", &self.one_device)
            .field("this_device", &self.this_device)
            .field("peer_verified", &self.peer_verified)
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

/// What the user decided, inside a running verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Accept,
    /// Begin the emoji comparison ourselves instead of waiting for the other side.
    Start,
    Match,
    Mismatch,
    /// Decline a request or abort a running verification; the other side is told.
    Cancel,
    /// Our request is unanswered: withdraw it and send a new one.
    Retry,
    /// The window goes away. A request that was not answered here is left as it is, for
    /// another device of the user, and nobody is told. What this device takes part in is
    /// cancelled.
    Leave,
}

pub enum VerifyCmd {
    /// Ask the user's other devices to verify this one.
    Request,
    /// Ask one particular device of the user for a verification: to verify it, if
    /// this device is verified, or else to get this one verified by it.
    RequestDevice {
        device_id: String,
    },
    /// Ask another Matrix user to verify identities in a direct chat.
    RequestUser {
        user_id: String,
    },
    Answer {
        flow: u64,
        answer: Answer,
    },
    /// Create the account's cross-signing keys if it has none. Tried without a
    /// password first; some servers then ask for the account password.
    SetUp {
        password: Option<Secret>,
    },
}

/// Never prints the password or target user id.
impl std::fmt::Debug for VerifyCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request => f.write_str("Request"),
            Self::RequestDevice { .. } => f.write_str("RequestDevice"),
            Self::RequestUser { .. } => f.write_str("RequestUser"),
            Self::Answer { flow, answer } => write!(f, "Answer({flow}, {answer:?})"),
            Self::SetUp { password } => write!(f, "SetUp(password: {})", password.is_some()),
        }
    }
}

/// How setting up cross-signing went.
#[derive(Clone, PartialEq, Eq)]
pub enum SetUpOutcome {
    Done,
    /// The server wants the account password; `rejected` if the one given was wrong.
    NeedsPassword {
        rejected: bool,
    },
    /// It is approved on the account's web page (`url`, where the server names one), and then
    /// set up is tried again.
    Web {
        url: Option<String>,
    },
    Failed(String),
}

/// Hand-written: the reason for a failure is the SDK's error text, and an address names the
/// server.
impl std::fmt::Debug for SetUpOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Done => f.write_str("Done"),
            Self::NeedsPassword { rejected } => write!(f, "NeedsPassword(rejected: {rejected})"),
            Self::Web { url } => write!(f, "Web(url: {})", url.is_some()),
            Self::Failed(_) => f.write_str("Failed"),
        }
    }
}

// ----- the worker side ----------------------------------------------------------------

/// A verification request that arrived.
pub struct Incoming {
    sender: OwnedUserId,
    flow_id: String,
    /// Sent in the last few minutes.
    fresh: bool,
    /// The message itself, if it came in a chat.
    event: Option<Box<AnyMessageLikeEvent>>,
    /// Whether the SDK was handed it once more ([`Verifier::look_again`]).
    again: bool,
}

/// A request or step further in the past or future than this is ignored (the SDK
/// allows ten minutes past and five minutes ahead; a few minutes of clock
/// difference are allowed for).
const FRESH_MS: u64 = 5 * 60 * 1000;

fn is_fresh_at(now: MilliSecondsSinceUnixEpoch, sent: MilliSecondsSinceUnixEpoch) -> bool {
    within(now, sent, FRESH_MS)
}

fn within(now: MilliSecondsSinceUnixEpoch, sent: MilliSecondsSinceUnixEpoch, ms: u64) -> bool {
    u64::from(now.get()).abs_diff(sent.get().into()) < ms
}

// ----- hurrying key requests ----------------------------------------------------------

/// A message that cannot be decrypted counts as new if it was sent this recently.
/// Anything older is history (a room being loaded, a backlog after a pause): its key
/// request may wait the 30 seconds. The time is the sender's server's, so the window
/// reaches as far ahead as back ([`within`]): a message stamped up to two minutes
/// into the future by a clock that runs fast still counts as new.
const UTD_FRESH_MS: u64 = 2 * 60 * 1000;
/// Nothing is hurried until the first sync of the session has been through for this
/// long: what arrives until then is the backlog.
const WAKE_SETTLE: Duration = Duration::from_secs(20);
/// At most this many wakes at once, and one more every [`WAKE_EVERY`] after that.
const WAKE_BURST: u32 = 2;
const WAKE_EVERY: Duration = Duration::from_secs(10);
/// How many megolm sessions are remembered as "seen undecryptable".
const WAKE_SESSIONS: usize = 512;

/// Decides which undecryptable messages are worth a wake of [`send_queued`], so that a
/// key request for a message that just arrived leaves at once, and nothing else costs
/// a request. Every limit holds whatever arrives:
///
/// - a megolm session gets one wake at most (the SDK asks for a session's key once,
///   so a second message of the same session has nothing new to send), and none if
///   it was first seen as history: its key was asked for when that was loaded. A
///   session that was refused only for the reasons below is not counted as seen, so
///   a later message of it (still new by its own time) can get the wake;
/// - only messages sent in the last two minutes count, and none before the session's
///   first sync has been through for a while;
/// - at most [`WAKE_BURST`] wakes in a row and one per [`WAKE_EVERY`] in the long run
///   (never more than eight in any minute), however many rooms and sessions there
///   are;
/// - none while no key request can be waiting: the SDK only asks when another of
///   this account's devices is verified.
///
/// Only session ids are kept, in memory, and nothing here is logged.
struct KeyRequestWakes {
    /// When the first sync of this session was through.
    live_since: Option<Instant>,
    /// Sessions a message of which could not be decrypted, oldest first.
    seen: VecDeque<String>,
    /// Wakes that may be made right now.
    ration: u32,
    /// When the ration was last counted up.
    counted: Instant,
}

impl KeyRequestWakes {
    fn new(now: Instant) -> Self {
        Self {
            live_since: None,
            seen: VecDeque::new(),
            ration: WAKE_BURST,
            counted: now,
        }
    }

    fn caught_up(&mut self, now: Instant) {
        self.live_since.get_or_insert(now);
    }

    /// A message of megolm session `session` could not be decrypted; `fresh` if it
    /// was sent just now, `askable` if the SDK can have queued a request for its key.
    /// Whether to wake for it.
    fn allow(&mut self, now: Instant, session: &str, fresh: bool, askable: bool) -> bool {
        if self.seen.iter().any(|seen| seen == session) {
            return false;
        }
        if !fresh {
            // History: its key was asked for when it was loaded. A later message of
            // the session has nothing new to send.
            self.remember(session);
            return false;
        }
        let settled = self
            .live_since
            .is_some_and(|since| now.saturating_duration_since(since) >= WAKE_SETTLE);
        if !settled || !askable {
            return false;
        }
        let earned = now.saturating_duration_since(self.counted).as_secs() / WAKE_EVERY.as_secs();
        if earned > 0 {
            let earned = u32::try_from(earned).unwrap_or(u32::MAX);
            self.ration = self.ration.saturating_add(earned).min(WAKE_BURST);
            self.counted = if self.ration == WAKE_BURST {
                now
            } else {
                self.counted + WAKE_EVERY * earned
            };
        }
        if self.ration == 0 {
            return false;
        }
        if self.ration == WAKE_BURST {
            // The wait for the next one starts when the full ration is first used.
            self.counted = now;
        }
        self.ration -= 1;
        self.remember(session);
        true
    }

    fn remember(&mut self, session: &str) {
        self.seen.push_back(session.to_owned());
        if self.seen.len() > WAKE_SESSIONS {
            self.seen.pop_front();
        }
    }
}

/// The megolm session of an encrypted event, if it has one.
fn megolm_session(content: &RoomEncryptedEventContent) -> Option<&str> {
    if let EncryptedEventScheme::MegolmV1AesSha2(megolm) = &content.scheme {
        Some(&megolm.session_id)
    } else {
        None
    }
}

fn is_fresh(sent: MilliSecondsSinceUnixEpoch) -> bool {
    is_fresh_at(MilliSecondsSinceUnixEpoch::now(), sent)
}

/// Aborts the wrapped task if dropped before it finishes (when a new flow is cancelled or
/// the session ends while waiting for an earlier withdrawal).
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Running {
    flow: u64,
    answers: UnboundedSender<Answer>,
    finished: Arc<AtomicBool>,
    awaits_keys: Arc<AtomicBool>,
    /// Set while `not_sent` is still telling the other devices that its failed request was
    /// withdrawn (bounded by [`HURRY`]). [`Verifier::launch`] hands the task to the next
    /// flow to wait on instead of aborting the cancel mid-flight.
    withdrawing: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

/// A request by the id of its message, with that itself if it came in a chat.
type Asked = (String, Option<Box<AnyMessageLikeEvent>>);

/// The last request of each person whose requests are looked at again.
type Looks = Arc<Mutex<BTreeMap<OwnedUserId, Asked>>>;

/// At how many people's requests at most; each look asks the server for their keys.
const LOOKS_AT_ONCE: usize = 8;

/// Someone's place in [`Looks`], for as long as it lives.
struct LookAgain {
    looks: Looks,
    sender: OwnedUserId,
}

impl LookAgain {
    /// `None` if they are looked at already (by this request from now on), or if there are
    /// too many.
    fn begin(looks: &Looks, incoming: Incoming) -> Option<Self> {
        let Incoming {
            sender,
            flow_id,
            event,
            ..
        } = incoming;
        let mut open = looks.lock().ok()?;
        if let Some(last) = open.get_mut(&sender) {
            *last = (flow_id, event);
            return None;
        }
        if open.len() >= LOOKS_AT_ONCE {
            tracing::warn!("too many verification requests from unknown devices");
            return None;
        }
        open.insert(sender.clone(), (flow_id, event));
        Some(Self {
            looks: looks.clone(),
            sender,
        })
    }

    fn last(&self) -> Option<Asked> {
        self.looks.lock().ok()?.get(&self.sender).cloned()
    }
}

impl Drop for LookAgain {
    fn drop(&mut self) {
        if let Ok(mut open) = self.looks.lock() {
            open.remove(&self.sender);
        }
    }
}

/// Hands the SDK the request of `sender` in `event`, if there is one. `false` while a
/// verification with them is going on, which is the answer to it then.
async fn offer(
    crypto: &CryptoHandle,
    sender: &UserId,
    event: Option<&AnyMessageLikeEvent>,
) -> bool {
    if let Some(event) = event {
        if crypto.verifies(sender).await {
            return false;
        }
        crypto.take_in(event).await;
    }
    true
}

/// Lives as long as a session: watches for requests and runs verifications.
pub struct Verifier {
    client: Client,
    crypto: CryptoHandle,
    events: crate::matrix::MatrixEventTx,
    incoming: UnboundedReceiver<Incoming>,
    /// The other end of `incoming`.
    requests: UnboundedSender<Incoming>,
    /// Requests that are looked at again; see [`Self::look_again`].
    looks: Looks,
    /// The requests that another device of ours has answered.
    elsewhere: Arc<Elsewhere>,
    direct_chats: DirectChats,
    /// Asked before a request goes out in a chat.
    door: Door,
    handlers: Vec<EventHandlerHandle>,
    next_flow: u64,
    running: Option<Running>,
    /// Everything else this session started (status watcher, set-up, key fetches,
    /// declining requests); all of it ends with the session.
    tasks: JoinSet<()>,
    /// Asks the status watcher to look again.
    refresh: Arc<Notify>,
    /// What the look at this device's own keys found.
    own_keys: own_keys::Found,
    /// Rations the wakes made for messages that cannot be decrypted.
    key_wakes: Arc<Mutex<KeyRequestWakes>>,
    /// Has the SDK send what it queued; see [`send_queued`].
    hurry: Arc<Notify>,
    /// Schedule used by [`await_signing_keys`]; defaults to [`KEY_WAIT`].
    #[cfg(test)]
    key_wait: &'static [(Duration, bool)],
}

/// An in-room verification request is for us only if it names us: in a room with
/// several people, everyone sees requests meant for someone else.
fn addressed_to(msgtype: &MessageType, own: Option<&UserId>) -> bool {
    matches!(msgtype, MessageType::VerificationRequest(request) if Some(&*request.to) == own)
}

/// Who is asked in `event`, if that is a verification request.
fn asks(event: &AnyMessageLikeEvent) -> Option<&UserId> {
    if let AnyMessageLikeEvent::RoomMessage(MessageLikeEvent::Original(message)) = event
        && let MessageType::VerificationRequest(request) = &message.content.msgtype
    {
        Some(&request.to)
    } else {
        None
    }
}

/// Whether this room event is a step of a verification taken by someone else just now
/// (anything after the request itself: ready, start, accept, key, mac, done, cancel).
/// The SDK may answer such a step by itself; see [`send_queued`].
fn in_room_step(event: &AnySyncMessageLikeEvent, own: Option<&UserId>) -> bool {
    is_step(
        &event.event_type(),
        event.sender(),
        event.origin_server_ts(),
        own,
    )
}

fn is_step(
    kind: &MessageLikeEventType,
    sender: &UserId,
    sent: MilliSecondsSinceUnixEpoch,
    own: Option<&UserId>,
) -> bool {
    is_step_kind(kind)
        && Some(sender) != own
        // Not history that comes in when a room is first loaded, nor skewed far into the future.
        && is_fresh(sent)
}

/// Whether messages of this kind belong to a verification in a room, after the request.
fn is_step_kind(kind: &MessageLikeEventType) -> bool {
    use MessageLikeEventType as T;
    matches!(
        kind,
        T::KeyVerificationReady
            | T::KeyVerificationStart
            | T::KeyVerificationAccept
            | T::KeyVerificationKey
            | T::KeyVerificationMac
            | T::KeyVerificationDone
            | T::KeyVerificationCancel
    )
}

/// Makes the SDK send what its verification code has queued, each time `wake` is
/// notified.
///
/// Some steps of a verification are answered by the SDK itself: our key after the other
/// side's key, our "done" (and the upload of our signature) after their confirmation,
/// a cancellation after a step that does not fit. It does not send these answers; it
/// queues them (`VerificationMachine::queue_up_content` in matrix-sdk-crypto),
/// and the queue is only emptied by `Client::send_outgoing_requests`, which is private
/// and which, under the `SyncService`, runs only when the encryption sync starts a new
/// request (`SlidingSync::send_sync_request`, guarded by `is_e2ee_enabled`). The room
/// list sync, which is the one that delivers verification steps taken in a room, does
/// not run it. So the answer to a step taken in a direct chat stays queued until the
/// encryption sync's long poll returns for some other reason: up to 30 seconds, twice
/// per verification (the emoji show late, and the other side waits for our "done").
/// Verifications between one's own devices are not affected: their steps arrive by the
/// encryption sync itself, which sends the queue with its next request.
///
/// Seen with the server test `other_people_verify_in_a_direct_chat`, which failed about
/// every other run. The local homeserver answers both polls when a room event arrives,
/// so it was a race there (a server that leaves the encryption poll alone would give
/// the full wait every time). From a failing run, SDK logs of the device under test:
///
/// ```text
/// 18:45:44.933435 sync_once{conn_id="encryption" pos="429863"}: Received response
/// 18:45:44.942276 sync_once{conn_id="room-list" pos="429863"}: Received response
/// 18:45:44.943630 sync_once{conn_id="encryption" pos="429868"}: Sending request
/// 18:45:44.943957 sync_once{conn_id="encryption" ..}:send_outgoing_requests: ..
/// 18:45:44.944305 sync_once{conn_id="room-list" ..}:handle_response:receive_any_event:
///                 SAS received an event and changed its state .. new_state=KeyReceived
/// 18:45:44.944348 .. Storing the request info, waiting for the request to be marked
///                 as sent
/// 18:46:14.9      (the test gives up; the encryption sync sent no request in between)
/// ```
///
/// The queue was read 0.4 ms before our key was put in it.
///
/// The SDK has no public call that empties the queue or ends that poll (short of
/// `SyncService::expire_sessions`, which starts both syncs over), so we end the poll
/// from outside: an empty `m.dummy` message to this very device ("should be ignored"
/// says the spec, and the SDK does: `OlmMachine::handle_to_device_event`) makes the
/// server answer the poll, and the SDK sends the queue with the request that follows.
/// The message carries nothing and goes to nobody else.
///
/// We never send the queue ourselves, so nothing can go out twice, and the order of
/// things does not matter: whether the message reaches the server before or after the
/// encryption sync's current request, that request is answered because of it and the
/// next one is made after the answer was queued (the handler that wakes us runs after
/// the SDK has worked the step in). If the message cannot be sent, or a server does
/// not answer the poll for it, the answer goes out as late as before. One small
/// request per wake at most; wakes that come while it is under way count as one.
///
/// The same nudge gets room-key requests on their way: the SDK queues one for our other
/// devices when a message that came by the room list sync cannot be decrypted
/// (`OlmMachine::decrypt_room_event_inner` calls `create_outgoing_key_request`, once per
/// megolm session and only while another device of ours is verified), and it would wait
/// for the encryption sync's next request like the answers above. Those wakes are
/// rationed by [`KeyRequestWakes`].
/// How long one nudge may take: a late one is worth nothing.
const HURRY: Duration = Duration::from_secs(10);

/// `bound`: [`HURRY`], shorter in a test. It is the browser's only bound (its SDK applies
/// no request timeout); natively the request's own timeout ends it too.
async fn send_queued(client: Client, wake: Arc<Notify>, bound: Duration) {
    loop {
        wake.notified().await;
        let (Some(user), Some(device)) = (client.user_id(), client.device_id()) else {
            continue;
        };
        let Ok(content) = Raw::<AnyToDeviceEventContent>::from_json_string("{}".to_owned()) else {
            continue;
        };
        let to = DeviceIdOrAllDevices::DeviceId(device.to_owned());
        let messages = BTreeMap::from([(user.to_owned(), BTreeMap::from([(to, content)]))]);
        let request =
            SendToDevice::new_raw(ToDeviceEventType::Dummy, TransactionId::new(), messages);
        // Once only, and not for long. The browser's SDK does not apply a request's
        // timeout, so the wait is bounded here too: without it one request that hangs
        // stopped every later nudge.
        let config = RequestConfig::new().disable_retry().timeout(HURRY);
        let sent = rt::timeout(bound, client.send(request).with_request_config(config)).await;
        // The queue is sent with the encryption sync's next request all the same.
        match sent {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not hurry the answer to a verification step"
            ),
            Err(_) => tracing::warn!(
                why = %crate::logsafe::TIMED_OUT,
                "could not hurry the answer to a verification step"
            ),
        }
    }
}

impl Verifier {
    /// `door` is the session's.
    pub(super) fn start(
        client: &Client,
        crypto: &CryptoHandle,
        events: crate::matrix::MatrixEventTx,
        door: Door,
    ) -> Self {
        let (tx, incoming) = unbounded_channel();
        let to_device = tx.clone();
        let from_device =
            client.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
                let tx = to_device.clone();
                async move {
                    let _ = tx.send(Incoming {
                        sender: ev.sender,
                        flow_id: ev.content.transaction_id.to_string(),
                        fresh: is_fresh(ev.content.timestamp),
                        event: None,
                        again: false,
                    });
                }
            });
        // Requests from other people arrive as messages in a direct chat.
        let own = client.user_id().map(ToOwned::to_owned);
        let requests = tx.clone();
        let in_room =
            client.add_event_handler(move |ev: OriginalSyncRoomMessageEvent, room: Room| {
                let addressed = addressed_to(&ev.content.msgtype, own.as_deref());
                let event = addressed.then(|| {
                    let event = ev.into_full_event(room.room_id().to_owned());
                    AnyMessageLikeEvent::RoomMessage(MessageLikeEvent::Original(event))
                });
                if let Some(request) = event.and_then(|e| Incoming::in_chat(&e, own.as_deref())) {
                    let _ = requests.send(request);
                }
                async {}
            });
        // Steps of a verification in a room: the SDK has worked them in by the time
        // handlers run, and queued its answer, which `send_queued` gets on its way.
        let wake = Arc::new(Notify::new());
        let own = client.user_id().map(ToOwned::to_owned);
        let poke = wake.clone();
        let elsewhere = Arc::new(Elsewhere::default());
        let answered = elsewhere.clone();
        let steps = client.add_event_handler(move |ev: AnySyncMessageLikeEvent| {
            let poke = poke.clone();
            answered.note(&ev, own.as_deref());
            let step = in_room_step(&ev, own.as_deref());
            async move {
                if step {
                    poke.notify_one();
                }
            }
        });
        // A message that is still encrypted when handlers run could not be decrypted
        // (handlers get the decrypted event otherwise), and the SDK has queued its
        // request for the key. Only events from sync come here, never loaded history.
        let key_wakes = Arc::new(Mutex::new(KeyRequestWakes::new(Instant::now())));
        // Whether a key request can be waiting at all; kept by the status watcher.
        let askable = Arc::new(AtomicBool::new(false));
        let can_ask = askable.clone();
        let ration = key_wakes.clone();
        let poke = wake.clone();
        // It may be a step of a verification: those are read once the key comes.
        let unread = Arc::new(late::Unreadable::default());
        let noted = unread.clone();
        let undecrypted = client.add_event_handler(
            move |ev: OriginalSyncRoomEncryptedEvent, room: Room, raw: RawEvent| {
                let fresh = within(
                    MilliSecondsSinceUnixEpoch::now(),
                    ev.origin_server_ts,
                    UTD_FRESH_MS,
                );
                let hurry = megolm_session(&ev.content).is_some_and(|session| {
                    let raw = Raw::from_json(raw.0);
                    noted.add(room.room_id(), session, raw, ev.origin_server_ts);
                    ration.lock().is_ok_and(|mut ration| {
                        ration.allow(
                            Instant::now(),
                            session,
                            fresh,
                            can_ask.load(Ordering::Relaxed),
                        )
                    })
                });
                if hurry {
                    poke.notify_one();
                }
                async {}
            },
        );
        let refresh = Arc::new(Notify::new());
        // After a verification, the other device sends the keys this one lacks. The SDK
        // has stored them by the time handlers run.
        let poke = refresh.clone();
        let secrets = client.add_event_handler(move |_: ToDeviceSecretSendEvent| {
            let poke = poke.clone();
            async move { poke.notify_one() }
        });
        let own_keys = own_keys::Found::new(refresh.clone(), wake.clone());
        let mut tasks = JoinSet::new();
        {
            let (client, door) = (client.clone(), door.clone());
            let events = events.clone();
            let refresh = refresh.clone();
            let askable = askable.clone();
            let own_keys = own_keys.clone();
            tasks.spawn(async move {
                crate::reply_guard::supervise_background_loop(
                    "verify::watch_security",
                    move || {
                        watch_security(
                            client.clone(),
                            door.clone(),
                            events.clone(),
                            refresh.clone(),
                            askable.clone(),
                            own_keys.clone(),
                        )
                    },
                )
                .await;
            });
        }
        let hurry = wake.clone();
        {
            let (client, crypto) = (client.clone(), crypto.clone());
            let (requests, hurry, elsewhere) = (tx.clone(), wake.clone(), elsewhere.clone());
            tasks.spawn(async move {
                crate::reply_guard::supervise_background_loop("verify::late", move || {
                    let (client, crypto, unread) = (client.clone(), crypto.clone(), unread.clone());
                    let (requests, hurry) = (requests.clone(), hurry.clone());
                    late::watch(client, crypto, unread, requests, hurry, elsewhere.clone())
                })
                .await;
            });
        }
        {
            let client = client.clone();
            tasks.spawn(async move {
                crate::reply_guard::supervise_background_loop("verify::send_queued", move || {
                    send_queued(client.clone(), wake.clone(), HURRY)
                })
                .await;
            });
        }
        Self {
            client: client.clone(),
            crypto: crypto.clone(),
            events,
            incoming,
            requests: tx,
            looks: Looks::default(),
            elsewhere,
            direct_chats: DirectChats::default(),
            door,
            handlers: vec![from_device, in_room, steps, secrets, undecrypted],
            next_flow: 0,
            running: None,
            tasks,
            refresh,
            own_keys,
            key_wakes,
            hurry,
            #[cfg(test)]
            key_wait: &KEY_WAIT,
        }
    }

    /// Where the look at this device's own keys tells what it found.
    pub(super) fn own_keys(&self) -> own_keys::Found {
        self.own_keys.clone()
    }

    /// With what the whole session changes its direct chats by.
    pub(super) fn with_direct_chats(mut self, direct_chats: DirectChats) -> Self {
        self.direct_chats = direct_chats;
        self
    }

    /// The first sync of the session is through: from a little later on, new messages
    /// that cannot be decrypted get their key request sent at once.
    pub fn caught_up(&self) {
        if let Ok(mut wakes) = self.key_wakes.lock() {
            wakes.caught_up(Instant::now());
        }
    }

    /// Runs `work` for this session only.
    fn spawn(&mut self, work: impl Future<Output = ()> + SendOutsideWasm + 'static) {
        // Forget the ones that are done.
        while self.tasks.try_join_next().is_some() {}
        self.tasks.spawn(work);
    }

    /// The next verification request that arrived. Never ends while the session lasts.
    pub async fn next_incoming(&mut self) -> Incoming {
        match self.incoming.recv().await {
            Some(incoming) => incoming,
            // Cannot happen while the handlers hold senders; wait forever if it does.
            None => pending().await,
        }
    }

    fn busy(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| !r.finished.load(Ordering::SeqCst) && !r.task.is_finished())
    }

    /// This device was verified a moment ago, and the last verification still waits for what
    /// its other device sends it then ([`await_signing_keys`]). (One that is over can be busy
    /// with other things, too.)
    fn keys_may_come(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.awaits_keys.load(Ordering::SeqCst))
    }

    pub async fn on_incoming(&mut self, incoming: Incoming) {
        let user_id = incoming.sender.clone();
        let own = self.client.user_id() == Some(&*user_id);
        if self.elsewhere.has(&incoming.flow_id) {
            tracing::info!("a verification request that another device of ours has answered");
            self.crypto.leave(&user_id, &incoming.flow_id).await;
            return;
        }
        let Some(request) = self
            .client
            .encryption()
            .get_verification_request(&user_id, &incoming.flow_id)
            .await
        else {
            // Too old, or not taken in by the SDK. It could not be read when the sync brought
            // it ([`late`]), or this device does not know the sender's device (yet): one of our
            // own devices that just logged in (the server reports new devices with the next
            // sync, which can take a while), or someone whose devices were never fetched
            // (nothing was sent to them yet). A request in a chat is looked at once more; any
            // other has to be sent again, and gets through once the keys are fetched.
            if incoming.fresh {
                let hopeless = incoming.again || incoming.event.is_none();
                if !incoming.again {
                    self.look_again(incoming, own);
                }
                if !hopeless {
                    return;
                }
                let _ = self.events.send(MatrixEvent::ActionFailed(if own {
                    "A device of yours that this one did not know yet asked for verification. \
                     Ask again from that device."
                        .to_owned()
                } else {
                    format!(
                        "{} asked to verify you before this device knew their keys. \
                         Ask them to try again.",
                        sanitize_line(user_id.as_str())
                    )
                }));
            }
            return;
        };
        if request.we_started()
            || !matches!(request.state(), VerificationRequestState::Requested { .. })
        {
            return;
        }
        if !own && own_identity_verified(&self.client).await == Some(false) {
            // Not declined: it is over for the user's other devices then, too, and one of them
            // may be verified.
            tracing::info!("a verification request while this device is not verified");
            self.crypto.leave(&user_id, &incoming.flow_id).await;
            let told = crate::verify::asked_unverified(&sanitize_line(user_id.as_str()));
            let _ = self.events.send(MatrixEvent::ActionFailed(told));
            return;
        }
        if !own && !self.keys_may_come() && !has_signing_keys(&self.client).await {
            // The same: a comparison here would verify nobody.
            tracing::info!("a verification request while this device lacks the signing keys");
            self.crypto.leave(&user_id, &incoming.flow_id).await;
            let told = crate::verify::asked_without_keys(&sanitize_line(user_id.as_str()));
            let _ = self.events.send(MatrixEvent::ActionFailed(told));
            return;
        }
        if self.busy() {
            // One at a time. Say no rather than leave the sender waiting.
            tracing::info!(
                own,
                "declining a verification request while another one runs"
            );
            let _ = self.events.send(MatrixEvent::ActionFailed(format!(
                "Declined a verification request from {}: another verification is running",
                sanitize_line(user_id.as_str())
            )));
            self.spawn(async move {
                if let Err(err) = request.cancel().await {
                    tracing::warn!(why = %crate::logsafe::kind(&err), "could not decline a verification request");
                }
            });
            return;
        }
        self.launch(Some(request), Target::Own);
    }

    /// Hands the SDK the request `incoming`, which it did not take in when the sync brought
    /// it: it could not be read then, or the sender's device was not known. In that case
    /// their keys are fetched first, also where there is no message to hand over. What the write
    /// fence cuts short is fetched after it: the request may still wait for its answer.
    ///
    /// One look per person at a time, which goes by their last request: the SDK ends both
    /// when it is told of two. And not at more than a few people at once.
    fn look_again(&mut self, incoming: Incoming, own: bool) {
        let Some(look) = LookAgain::begin(&self.looks, incoming) else {
            return;
        };
        let (client, crypto) = (self.client.clone(), self.crypto.clone());
        let (requests, door) = (self.requests.clone(), self.door.clone());
        self.spawn(async move {
            let sender = &look.sender;
            let Some((mut flow_id, mut event)) = look.last() else {
                return;
            };
            if !offer(&crypto, sender, event.as_deref()).await {
                return;
            }
            let keys = client.encryption();
            if keys
                .get_verification_request(sender, &flow_id)
                .await
                .is_none()
            {
                tracing::info!(own, "verification request from an unknown device");
                let fetched = door.ask_for_identity_whenever(&client, sender, requests::STEP);
                if let Err(unsaid) = fetched.await {
                    tracing::warn!(own, why = %unsaid.why(), "could not fetch the sender's keys");
                }
                let Some(last) = look.last() else {
                    return;
                };
                (flow_id, event) = last;
                if !offer(&crypto, sender, event.as_deref()).await {
                    return;
                }
            }
            if event.is_some() {
                let _ = requests.send(Incoming {
                    sender: sender.clone(),
                    flow_id,
                    fresh: true,
                    event: None,
                    again: true,
                });
            }
        });
    }

    pub async fn handle(&mut self, command: VerifyCmd) {
        match command {
            VerifyCmd::Request => {
                if self.busy() {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "A verification is already running".to_owned(),
                    ));
                } else {
                    self.launch(None, Target::Own);
                }
            }
            VerifyCmd::RequestDevice { device_id } => {
                if self.busy() {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "A verification is already running".to_owned(),
                    ));
                } else {
                    self.launch(None, Target::Device(device_id.into()));
                }
            }
            VerifyCmd::RequestUser { user_id } => {
                if self.busy() {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "A verification is already running".to_owned(),
                    ));
                    return;
                }
                let Ok(parsed) = matrix_sdk::ruma::UserId::parse(&user_id) else {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "That is not a valid Matrix user ID.".to_owned(),
                    ));
                    return;
                };
                if self.client.user_id() == Some(&*parsed) {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "Use Settings → Encryption to verify your own device.".to_owned(),
                    ));
                    return;
                }
                self.launch(None, Target::User(parsed));
            }
            VerifyCmd::Answer { flow, answer } => match &self.running {
                Some(running) if running.flow == flow => {
                    let _ = running.answers.send(answer);
                }
                // A late click on a verification that is over.
                _ => {}
            },
            VerifyCmd::SetUp { password } => {
                let client = self.client.clone();
                let events = self.events.clone();
                let (refresh, door) = (self.refresh.clone(), self.door.clone());
                self.spawn(async move {
                    let making = own_identity_there(&client, &door, password);
                    set_up(events, refresh, making, refresh_own_keys(&client, &door)).await;
                });
            }
        }
    }

    /// Runs a verification: an incoming `request`, or a new request to whom `target`
    /// says (for an incoming one it says nothing). Only called when no other one runs.
    fn launch(&mut self, request: Option<VerificationRequest>, target: Target) {
        let wait_for = if let Some(old) = self.running.take() {
            if old.withdrawing.load(Ordering::SeqCst) {
                // `not_sent` is still withdrawing the previous failed request (bounded by
                // `HURRY`): let the next flow wait for it instead of aborting the cancel.
                Some(AbortOnDrop(old.task))
            } else {
                // Over already; at most still waiting for its signature or keys to show up.
                old.task.abort();
                None
            }
        } else {
            None
        };
        self.next_flow += 1;
        let (answers, answer_rx) = unbounded_channel();
        let finished = Arc::new(AtomicBool::new(false));
        let awaits_keys = Arc::new(AtomicBool::new(false));
        let withdrawing = Arc::new(AtomicBool::new(false));
        let (peer, own, this_device) = match &target {
            Target::User(user_id) => (sanitize_line(user_id.as_str()), false, false),
            // Until the request is made and the device's name is known.
            Target::Device(device) => (sanitize_line(device.as_str()), true, true),
            Target::Own => (OTHER_DEVICES.to_owned(), true, true),
        };
        let flow_id = self.next_flow;
        let peer_fail = peer.clone();
        let flow = Flow {
            id: flow_id,
            events: self.events.clone(),
            refresh: self.refresh.clone(),
            hurry: self.hurry.clone(),
            finished: finished.clone(),
            awaits_keys: awaits_keys.clone(),
            withdrawing: withdrawing.clone(),
            wait_for,
            peer,
            target,
            own,
            this_device,
            peer_verified: false,
            crypto: self.crypto.clone(),
            elsewhere: self.elsewhere.clone(),
            direct_chats: self.direct_chats.clone(),
            door: self.door.clone(),
            early: None,
            begins: false,
            said_no: false,
            last: None,
            #[cfg(test)]
            key_wait: self.key_wait,
        };
        let client = self.client.clone();
        let task = spawn_guarded_flow(
            flow_id,
            peer_fail,
            own,
            this_device,
            self.events.clone(),
            finished.clone(),
            flow.run(client, request, answer_rx),
        );
        self.running = Some(Running {
            flow: flow_id,
            answers,
            finished,
            awaits_keys,
            withdrawing,
            task,
        });
    }

    #[cfg(test)]
    fn launch_for_test(
        &mut self,
        work: impl std::future::Future<Output = ()> + SendOutsideWasm + 'static,
    ) -> u64 {
        if let Some(old) = self.running.take() {
            old.task.abort();
        }
        self.next_flow += 1;
        let flow_id = self.next_flow;
        let (answers, _answer_rx) = unbounded_channel();
        let finished = Arc::new(AtomicBool::new(false));
        let awaits_keys = Arc::new(AtomicBool::new(false));
        let withdrawing = Arc::new(AtomicBool::new(false));
        let task = spawn_guarded_flow(
            flow_id,
            "peer".to_owned(),
            true,
            true,
            self.events.clone(),
            finished.clone(),
            work,
        );
        self.running = Some(Running {
            flow: flow_id,
            answers,
            finished,
            awaits_keys,
            withdrawing,
            task,
        });
        flow_id
    }

    fn remove_handlers(&mut self) {
        for handler in self.handlers.drain(..) {
            self.client.remove_event_handler(handler);
        }
    }

    /// Ends the session's verification work. A running verification is cancelled
    /// (briefly waiting for the other side to be told), a request that nobody has answered is
    /// left to the user's other devices; everything else stops.
    pub async fn stop(mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            if !running.finished.load(Ordering::SeqCst) {
                let _ = running.answers.send(Answer::Leave);
                let mut task = running.task;
                if rt::timeout(Duration::from_secs(2), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                }
            } else {
                running.task.abort();
            }
        }
        self.tasks.shutdown().await;
    }

    /// Ends verification work locally without sending any cancel request over the
    /// network (used when the session is abandoned after losing tab ownership).
    pub async fn abandon(mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            running.task.abort();
        }
        self.tasks.shutdown().await;
    }
}

/// Does `making`, which sees to it that the server has an identity of the account, and tells what
/// came of it. Once it is there, `looking` fetches it before: the app looks at how things stand
/// when it is told. The status is looked at again in every case.
async fn set_up(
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

/// Runs the verification `flow_id` in a task of its own. It tells its stages itself; if it
/// panics before the last one, that it is over is told here. `finished` says so in every case, also
/// after an abort: with it the next verification may begin ([`Verifier::busy`]).
fn spawn_guarded_flow(
    flow_id: u64,
    peer: String,
    own: bool,
    this_device: bool,
    events: crate::matrix::MatrixEventTx,
    finished: Arc<AtomicBool>,
    work: impl Future<Output = ()> + SendOutsideWasm + 'static,
) -> JoinHandle<()> {
    let finished_drop = Arc::clone(&finished);
    rt::spawn(async move {
        let _mark_done = crate::reply_guard::ReplyOnDrop::new(move || {
            finished_drop.store(true, Ordering::SeqCst);
        });
        let stopped = MatrixEvent::Verification(VerifyUpdate {
            flow: flow_id,
            peer,
            own,
            one_device: false,
            this_device,
            peer_verified: false,
            stage: VerifyStage::Cancelled {
                reason: "Verification failed unexpectedly.".to_owned(),
            },
        });
        let whole = async {
            work.await;
            true
        };
        let ended = caught("verify::flow", false, whole).await;
        // (`finished` already: the last stage was told, and stays the last one.)
        if !ended && !finished.swap(true, Ordering::SeqCst) {
            events.tell(stopped);
        }
    })
}

impl Drop for Verifier {
    fn drop(&mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            running.task.abort();
        }
    }
}

/// Sets encryption up as [`VerifyCmd::SetUp`] does.
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) async fn set_up_cross_signing(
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
async fn own_identity_there(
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
const UNPUBLISHED: &[u8] = b"matrix-rat.identity-unpublished";

/// An identity is about to be made for the account, unless the store has one.
pub(super) async fn making_identity(client: &Client) {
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
pub(super) async fn identity_not_made(client: &Client) {
    if let Some(own) = client.user_id()
        && matches!(client.encryption().get_user_identity(own).await, Ok(None))
    {
        identity_is_out(client).await;
    }
}

/// The account's identity on the server, next to the one this device knows for sure.
pub(super) enum OnServer {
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
async fn made_here(client: &Client, door: &Door) -> matrix_sdk::Result<Option<OnServer>> {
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
pub(super) async fn on_server(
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
pub(super) async fn identity_is_out(client: &Client) {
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
async fn refresh_own_keys(client: &Client, door: &Door) {
    if let Some(user_id) = client.user_id()
        && let Err(unsaid) = door
            .ask_for_identity_whenever(client, user_id, BOTH_TRIES)
            .await
    {
        tracing::warn!(why = %unsaid.why(), "could not fetch our own keys");
    }
}

/// This device holds the private self-signing and user-signing keys: what it needs to
/// verify the account's other devices and other people. The master key is left out:
/// some clients keep it to themselves.
async fn has_signing_keys(client: &Client) -> bool {
    client
        .encryption()
        .cross_signing_status()
        .await
        .is_some_and(|status| status.has_self_signing && status.has_user_signing)
}

/// Whether the account's identity, as this device has confirmed it, has signed this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signature {
    /// It has: that makes this device verified.
    There,
    /// Not as far as is known here.
    Missing,
    /// The identity is one that this device has not confirmed, so its signature says nothing
    /// here.
    Unconfirmed,
}

async fn own_signature(client: &Client) -> Signature {
    // One answer to both questions, about the identity as it was read once: it can be replaced
    // at any moment.
    if matches!(
        client.encryption().get_own_device().await,
        Ok(Some(device)) if device.is_verified_with_cross_signing()
    ) {
        Signature::There
    } else if own_identity_verified(client).await == Some(false) {
        Signature::Unconfirmed
    } else {
        Signature::Missing
    }
}

/// Whether a verification with another device of the account verifies this one. A device that
/// is verified but lacks the signing keys gets them with a new verification: it is the one
/// being verified then, too. So is one that is signed, but by an identity it has not confirmed.
async fn needs_verifying(client: &Client) -> bool {
    !(own_signature(client).await == Signature::There && has_signing_keys(client).await)
}

/// How long the other device has to sign this one while the window says that it is waited
/// for. It does that as soon as it hears that the comparison is over, which takes a second or
/// two.
const SIGNED_WITHIN: Duration = Duration::from_secs(12);

/// Waits for the signature that makes this device verified ([`SIGNED_WITHIN`]), as long as the
/// identity stays the confirmed one. The server is asked again and again: the signature
/// otherwise shows up when it next mentions a change.
async fn signed_in_time(client: &Client, door: &Door) -> Signature {
    let asking = async {
        for delay in [300, 700, 1000, 2000, 3000, 4000] {
            rt::sleep(Duration::from_millis(delay)).await;
            if own_signature(client).await == Signature::Missing {
                refresh_own_keys(client, door).await;
            }
            let signature = own_signature(client).await;
            if signature != Signature::Missing {
                return signature;
            }
        }
        Signature::Missing
    };
    rt::timeout(SIGNED_WITHIN, asking)
        .await
        .unwrap_or(Signature::Missing)
}

/// After how many seconds the server is asked for a signature that has not come in time, each
/// counted from the one before. The other device signs nothing any more once it has heard
/// nothing of the comparison for a minute (matrix-sdk 0.21).
const ASK_FOR_SIGNATURE: [u64; 4] = if cfg!(test) {
    [1, 2, 3, 4]
} else {
    [5, 10, 20, 40]
};

/// Goes on waiting for it while it can still come: until the last of [`ASK_FOR_SIGNATURE`]. A
/// sync can bring it in between, and later than that the status says so ([`watch_security`]).
async fn signed_at_last(client: &Client, door: &Door) -> Signature {
    let encryption = client.encryption();
    let mut states = verification_states(&encryption);
    for delay in ASK_FOR_SIGNATURE {
        let ask = rt::sleep(Duration::from_secs(delay));
        pin_mut!(ask);
        loop {
            let signature = own_signature(client).await;
            if signature != Signature::Missing {
                return signature;
            }
            tokio::select! {
                Some(_) = states.next() => {}
                () = &mut ask => break,
            }
        }
        refresh_own_keys(client, door).await;
    }
    own_signature(client).await
}

/// Whether this device still lacks any of the account's cross-signing private keys
/// (master, self-signing, user-signing) or the backup decryption key when recovery says
/// one is needed.
async fn needs_secrets(client: &Client) -> bool {
    let encryption = client.encryption();
    let complete = encryption
        .cross_signing_status()
        .await
        .is_some_and(|status| status.is_complete());
    if !complete {
        return true;
    }
    recovery_here(client).await == RecoveryStatus::NeedsKey
        && !encryption.backups().are_enabled().await
}

/// Hard cap on secret re-requests per verification after the other device has signed this
/// one.
const MAX_SECRET_RETRIES: u8 = 2;

/// When [`await_signing_keys`] looks for the keys after this device is signed, and whether
/// to ask the other devices once more at that look (`(delay, ask_again)`).
///
/// Retries go out at 3 s and 15 s (at most two):
/// - 3 s leaves normal replies to the SDK's initial requests untouched so keys that arrive in
///   time cause no second request;
/// - 12 s between the two retries lets even a slow answer (3–9 s) to the first retry arrive
///   before the second replaces its request id in the store;
/// - 16 s after the last retry leaves the final request id unreplaced through the 30 s grace.
const KEY_WAIT: [(Duration, bool); 7] = [
    (Duration::ZERO, false),
    (Duration::from_secs(1), false),
    (Duration::from_secs(2), true),
    (Duration::from_secs(1), false),
    (Duration::from_secs(3), false),
    (Duration::from_secs(8), true),
    (Duration::from_secs(16), false),
];

/// After this device was verified and signed: the other device sends it the signing keys it
/// lacks. When both sides confirm within one round trip, this device's `m.key.verification.done`
/// can overtake its own `m.key.verification.mac` at the other device (or a secret request can
/// arrive before `done`), so the other device does not trust this one yet when the first
/// `m.secret.request`s arrive and drops them. Once the other device's signature on this one is
/// present, this asks again up to [`MAX_SECRET_RETRIES`] times if any key is still missing.
async fn await_signing_keys(
    client: &Client,
    crypto: &CryptoHandle,
    refresh: &Notify,
    hurry: &Notify,
    awaits_keys: &AtomicBool,
    key_wait: &[(Duration, bool)],
) {
    let mut retries = 0u8;
    for &(delay, ask) in key_wait {
        rt::sleep(delay).await;
        let signing = has_signing_keys(client).await;
        if signing {
            awaits_keys.store(false, Ordering::SeqCst);
        }
        let missing = needs_secrets(client).await;
        refresh.notify_one();
        if !missing {
            return;
        }
        if ask && retries < MAX_SECRET_RETRIES {
            if own_signature(client).await != Signature::There {
                tracing::info!("this device is no longer signed; stopping key wait");
                return;
            }
            if crypto.ask_for_missing_secrets(client).await {
                retries += 1;
                hurry.notify_one();
                tracing::info!(
                    attempt = retries,
                    "asking other devices again for missing keys"
                );
            }
        }
    }
    if !has_signing_keys(client).await {
        // The other device went offline or never sends the keys; the status says so, and the
        // app offers the way out.
        tracing::info!("this device is verified, but its signing keys did not come");
    }
}

/// `Sas::changes`, boxed: `Send` on native, as the verification's task must be, and not in
/// the browser, where the stream is not `Send` (as matrix-sdk's own `BoxFuture`).
#[cfg(not(target_family = "wasm"))]
type SasStream = Pin<Box<dyn Stream<Item = SasState> + Send>>;
#[cfg(target_family = "wasm")]
type SasStream = Pin<Box<dyn Stream<Item = SasState>>>;

/// Our device begins the comparison by itself this long after the other one's yes. That one
/// may have begun, too, and then its beginning comes with the same news and counts.
const BEGIN_AFTER: Duration = Duration::from_millis(250);

/// Begins the emoji comparison, unless the other side has, or the request is over: the SDK
/// (0.21) takes a second beginning from here for another verification at the same time, and
/// ends both.
async fn begin(request: &VerificationRequest) -> matrix_sdk::Result<()> {
    if matches!(request.state(), VerificationRequestState::Ready { .. }) {
        request.start_sas().await?;
    }
    Ok(())
}

/// How often a comparison is looked at that the other side has finished already, and for
/// how long: half a minute, which its confirmation has to arrive.
const LOOK_AGAIN: Duration = Duration::from_millis(250);
const LOOKS: u32 = 120;

/// One verification, from request to result. Runs on its own task.
struct Flow {
    id: u64,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    /// Has the SDK send what it queued; see [`send_queued`].
    hurry: Arc<Notify>,
    finished: Arc<AtomicBool>,
    /// While it waits for the signing keys ([`await_signing_keys`]).
    awaits_keys: Arc<AtomicBool>,
    /// While `not_sent` is still sending the withdrawal of a failed request.
    withdrawing: Arc<AtomicBool>,
    /// An earlier flow still withdrawing its failed own-device request.
    wait_for: Option<AbortOnDrop>,
    peer: String,
    target: Target,
    own: bool,
    this_device: bool,
    /// This device trusts the other side's device already.
    peer_verified: bool,
    crypto: CryptoHandle,
    /// The requests that another device of ours has answered.
    elsewhere: Arc<Elsewhere>,
    direct_chats: DirectChats,
    door: Door,
    /// The other side was done before the comparison was over here: how often it was
    /// looked at since our own confirmation.
    early: Option<u32>,
    /// Ours was the request, the other side said yes, and the comparison is to begin.
    begins: bool,
    /// The user ended it here.
    said_no: bool,
    /// The stage last sent to the UI.
    last: Option<VerifyStage>,
    /// Schedule used by [`await_signing_keys`].
    #[cfg(test)]
    key_wait: &'static [(Duration, bool)],
}

/// Whom a request of ours goes to.
enum Target {
    /// All of the user's other devices.
    Own,
    /// One of them.
    Device(OwnedDeviceId),
    /// Another person, in a direct chat.
    User(OwnedUserId),
}

/// What became of a verification request.
enum Ended {
    /// Done, cancelled, or abandoned by the worker.
    Over,
    /// The user asked again: here is the new request.
    Replaced(VerificationRequest),
}

impl Flow {
    fn show(&mut self, stage: VerifyStage) {
        if self.last.as_ref() == Some(&stage) {
            return;
        }
        if stage.is_final() {
            self.finished.store(true, Ordering::SeqCst);
            // Signatures and secrets change the status; look again.
            self.refresh.notify_one();
        }
        let _ = self.events.send(MatrixEvent::Verification(VerifyUpdate {
            flow: self.id,
            peer: self.peer.clone(),
            own: self.own,
            one_device: matches!(self.target, Target::Device(_)),
            this_device: self.this_device,
            peer_verified: self.peer_verified,
            stage: stage.clone(),
        }));
        self.last = Some(stage);
    }

    fn done(&self) -> bool {
        self.last.as_ref().is_some_and(VerifyStage::is_final)
    }

    fn fail(&mut self, what: &'static str, err: impl std::error::Error + 'static) {
        let told = could_not(what, &err);
        let _ = self.events.send(MatrixEvent::ActionFailed(told));
    }

    fn set_peer(
        &mut self,
        user_id: &UserId,
        own_user: &UserId,
        name: Option<&str>,
        device: &DeviceId,
    ) {
        self.own = user_id == own_user;
        self.peer = if self.own {
            device_label(name, device)
        } else {
            sanitize_line(user_id.as_str())
        };
    }

    /// Sends our request: to the one device this verification is meant for, to all of the
    /// user's other devices, or to another person.
    async fn request(
        &mut self,
        client: &Client,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Result<VerificationRequest, String> {
        match &self.target {
            Target::Device(device) => {
                let (request, label) = request_device(client, device).await?;
                self.peer = label;
                Ok(request)
            }
            Target::User(user_id) => {
                let user_id = user_id.clone();
                self.request_user(client, &user_id, answers).await
            }
            Target::Own => request_own(client).await,
        }
    }

    /// Sends a verification request to another person, in the direct chat with them.
    ///
    /// Only once they are in it. The SDK would ask in the very moment it made the chat, and
    /// a request from before someone joined is history to them: no client answers it.
    async fn request_user(
        &mut self,
        client: &Client,
        user_id: &UserId,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Result<VerificationRequest, String> {
        // Only where that is known: while the store does not say, it may be all right.
        if own_identity_verified(client).await == Some(false) {
            return Err(THIS_DEVICE_FIRST.to_owned());
        }
        // Before anybody is invited: whether there is something to verify at all.
        let mut identity =
            unless_cancelled(answers, identity_of(client, &self.door, user_id)).await??;
        let (chat, made) = match client.get_dm_room(user_id) {
            Some(chat) => (chat, false),
            // Encrypted, marked as direct, and the other person is invited. Not given up
            // halfway when the user cancels: the chat would be there without its mark. The
            // popup is closed by then, and nothing more is done.
            None => {
                let start = self.direct_chats.start(client, user_id);
                match rt::timeout(super::manage::STEPS, start).await {
                    Ok(Ok(chat)) => (chat, true),
                    Ok(Err(NotChanged::NotTaken(err))) => {
                        return Err(could_not("start a chat with them", &err));
                    }
                    Ok(Err(not)) => return Err(not.failed("start a chat with them").could_not()),
                    Err(_) => return Err("Starting a chat with them timed out".to_owned()),
                }
            }
        };
        if self
            .wait_for_join(client, &chat, user_id, made, answers)
            .await?
        {
            // Some time went by: they may have logged in only now.
            identity =
                unless_cancelled(answers, identity_of(client, &self.door, user_id)).await??;
        }
        unless_cancelled(answers, know_member(&chat, user_id, &self.door)).await?;
        self.show(VerifyStage::Waiting);
        // (If the chat was forgotten or unmarked meanwhile, the SDK starts another, without its
        // turn in `direct_chats`, but in the list that the server has.)
        self.door
            .check_live(&chat)
            .map_err(|blocked| format!("Could not {ASK}: {blocked}"))?;
        let methods = vec![VerificationMethod::SasV1];
        let asking = identity.request_verification_with_methods(methods);
        match self.door.send(super::manage::STEPS, asking).await {
            Ok(asked) => asked.map_err(|err| could_not(ASK, &err)),
            Err(given_up) => Err(given_up.in_words("the verification request was sent")),
        }
    }

    /// Waits until `user_id` is in `chat`, inviting them if they are not (`invited`: they
    /// have just been). Whether there was anything to wait for.
    async fn wait_for_join(
        &mut self,
        client: &Client,
        chat: &Room,
        user_id: &UserId,
        mut invited: bool,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Result<bool, String> {
        // Before the first look, so no news is missed.
        let mut news = chat.subscribe_to_updates();
        let began = Instant::now();
        let mut waited = false;
        while began.elapsed() < JOIN_WITHIN {
            // What is known of up to here is not news after the question.
            while news.try_recv().is_ok() {}
            match unless_cancelled(answers, membership(chat, user_id)).await? {
                // (The SDK has to know the chat as the one with them, which the sync tells
                // it: it would make a second one.)
                Ok(Some(MembershipState::Join)) => {
                    if client.get_dm_room(user_id).is_some() {
                        return Ok(waited);
                    }
                }
                Ok(Some(MembershipState::Invite)) => invited = true,
                Ok(Some(_)) if invited => {
                    return Err(format!(
                        "{} did not accept the invitation to your chat",
                        self.peer
                    ));
                }
                // The server does not show the invitation yet: a second one would be refused.
                Ok(None) if invited => {}
                // They left the chat, or it is an old one they never were in.
                Ok(_) => {
                    unless_cancelled(answers, super::invite::invite_alone(chat, user_id))
                        .await?
                        .map_err(|err| could_not("invite them to your chat", &err))?;
                    invited = true;
                }
                // It may answer the next time.
                Err(why) => tracing::debug!(
                    %why,
                    "could not tell whether someone to verify is in the chat"
                ),
            }
            waited = true;
            self.show(VerifyStage::Invited);
            // Until something happens in the chat, and now and then without that. Never
            // more than one question a second.
            let told = async {
                if matches!(news.recv().await, Err(RecvError::Closed)) {
                    pending::<()>().await;
                }
            };
            let pause = async {
                rt::sleep(JOIN_AT_MOST_EVERY).await;
                tokio::select! {
                    () = told => {}
                    () = rt::sleep(JOIN_LOOK_AGAIN) => {}
                }
            };
            unless_cancelled(answers, pause).await?;
        }
        Err(format!(
            "{} has not accepted the invitation to your chat yet. Verify them once they are in it.",
            self.peer
        ))
    }

    async fn run(
        mut self,
        client: Client,
        request: Option<VerificationRequest>,
        mut answers: UnboundedReceiver<Answer>,
    ) {
        let mut request = match request {
            Some(request) => request,
            None => {
                // Who verifies whom, and whose name to say: before the first word is said.
                if !matches!(self.target, Target::User(_)) {
                    self.this_device = needs_verifying(&client).await;
                }
                if let Target::Device(device) = &self.target
                    && let Some(name) = name_of(&client, device).await
                {
                    self.peer = name;
                }
                self.show(match &self.target {
                    Target::User(user_id) if client.get_dm_room(user_id).is_none() => {
                        VerifyStage::Invited
                    }
                    Target::User(_) | Target::Device(_) | Target::Own => VerifyStage::Waiting,
                });
                if !matches!(self.target, Target::User(_))
                    && let Some(mut old) = self.wait_for.take()
                {
                    let waiting = rt::timeout(HURRY, &mut old.0);
                    if let Err(reason) = unless_cancelled(&mut answers, waiting).await {
                        // Keep the first request's withdrawal alive while this flow ends: if
                        // a third verification starts right after, `launch` hands this task
                        // on to wait for it instead of aborting the cancel mid-flight.
                        self.withdrawing.store(true, Ordering::SeqCst);
                        self.show(VerifyStage::Cancelled { reason });
                        let _ = rt::timeout(HURRY, &mut old.0).await;
                        self.withdrawing.store(false, Ordering::SeqCst);
                        return;
                    }
                }
                match self.request(&client, &mut answers).await {
                    Ok(request) => request,
                    Err(reason) => return self.not_sent(&client, reason).await,
                }
            }
        };
        if !request.is_self_verification() {
            self.own = false;
            self.peer = sanitize_line(request.other_user_id().as_str());
        }
        self.this_device = request.is_self_verification() && needs_verifying(&client).await;
        while let Ended::Replaced(new) = self.follow(&client, &request, &mut answers).await {
            request = new;
        }
        if self.last == Some(VerifyStage::Unsigned) {
            match signed_at_last(&client, &self.door).await {
                Signature::There => self.show(VerifyStage::Done),
                Signature::Unconfirmed => self.show(VerifyStage::Unconfirmed),
                Signature::Missing => {}
            }
        }
        if self.this_device && self.last == Some(VerifyStage::Done) {
            self.awaits_keys.store(true, Ordering::SeqCst);
            // (Also when a new verification or the end of the session stops this one.)
            let awaits_keys = self.awaits_keys.clone();
            let _over = crate::reply_guard::ReplyOnDrop::new(move || {
                awaits_keys.store(false, Ordering::SeqCst);
            });
            #[cfg(test)]
            let key_wait = self.key_wait;
            #[cfg(not(test))]
            let key_wait = &KEY_WAIT;
            await_signing_keys(
                &client,
                &self.crypto,
                &self.refresh,
                &self.hurry,
                &self.awaits_keys,
                key_wait,
            )
            .await;
        }
    }

    /// Follows one request until it ends, or the user replaces it.
    async fn follow(
        &mut self,
        client: &Client,
        request: &VerificationRequest,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Ended {
        let elsewhere = self.elsewhere.clone();
        // Subscribe before reading the current state, so no change is missed.
        let changes = request.changes();
        pin_mut!(changes);
        let mut sas: Option<SasVerification> = None;
        let mut sas_changes: Option<SasStream> = None;
        self.on_request(client, request, request.state(), &mut sas, &mut sas_changes)
            .await;

        while !self.done() {
            tokio::select! {
                state = changes.next() => match state {
                    Some(state) => self.on_request(client, request, state, &mut sas, &mut sas_changes).await,
                    None => break,
                },
                Some(state) = async {
                    match sas_changes.as_mut() {
                        Some(stream) => stream.next().await,
                        None => pending().await,
                    }
                } => {
                    if let Some(current) = sas.clone() {
                        self.on_sas(client, &current, state).await;
                    }
                }
                answer = answers.recv() => match answer {
                    Some(Answer::Retry) => {
                        if let Some(new) = self.retry(client, request, answers).await {
                            return Ended::Replaced(new);
                        }
                    }
                    Some(Answer::Leave) => {
                        if unanswered(request) {
                            self.crypto.leave(request.other_user_id(), request.flow_id()).await;
                        } else if !request.is_done() && !request.is_cancelled() {
                            self.answer(request, sas.as_ref(), Answer::Cancel).await;
                        }
                        break;
                    }
                    // The worker let go of this verification.
                    None => break,
                    Some(answer) => self.answer(request, sas.as_ref(), answer).await,
                },
                () = elsewhere.answered(request.flow_id()), if unanswered(request) => {
                    // First: what comes next may be another request of theirs.
                    self.crypto.leave(request.other_user_id(), request.flow_id()).await;
                    self.show(VerifyStage::Cancelled {
                        reason: ANSWERED_ELSEWHERE.to_owned(),
                    });
                }
                () = rt::sleep(BEGIN_AFTER), if self.begins => {
                    self.begins = false;
                    if let Err(err) = begin(request).await {
                        self.fail("start the emoji comparison", err);
                    }
                }
                () = rt::sleep(LOOK_AGAIN), if self.early.is_some() => {
                    if let Some(sas) = &sas {
                        self.catch_up(request, sas).await;
                    }
                }
            }
        }
        Ended::Over
    }

    /// The other side is done, the comparison here is not: its confirmation is still on
    /// the way, or has come after its `done` ([`CryptoHandle::done_again`]).
    async fn catch_up(&mut self, request: &VerificationRequest, sas: &SasVerification) {
        // (Before our own confirmation it is still the user's turn; and once the
        // comparison is over, its news say so.)
        let (Some(looked), SasState::Confirmed) = (&mut self.early, sas.state()) else {
            return;
        };
        *looked += 1;
        if *looked <= LOOKS {
            self.crypto.done_again(request).await;
            if sas.is_done() {
                // `done_again` ran outside sync, so what it queued (a signature upload on
                // the verified device, or secret requests on the new one) would otherwise
                // wait for the encryption sync's long poll.
                self.hurry.notify_one();
            }
            return;
        }
        tracing::warn!(
            flow = self.id,
            "the other side's confirmation of a verification never came"
        );
        self.show(VerifyStage::Cancelled {
            reason: "The other side finished, but its confirmation never arrived here, so \
                     nothing was verified. Verify again."
                .to_owned(),
        });
    }

    /// Withdraws our unanswered request and sends a new one. The SDK cancels both
    /// requests if a new one starts while the old one is still open, so the old one is
    /// cancelled (which the SDK records at once, before sending) before asking again.
    async fn retry(
        &mut self,
        client: &Client,
        request: &VerificationRequest,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Option<VerificationRequest> {
        let unanswered = request.we_started()
            && matches!(request.state(), VerificationRequestState::Created { .. });
        if !unanswered {
            return None;
        }
        if let Err(err) = request.cancel().await {
            // The SDK has marked it cancelled all the same; only the other devices may
            // keep showing it until it times out.
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not withdraw a verification request");
        }
        debug_assert!(request.is_cancelled());
        match self.request(client, answers).await {
            Ok(new) => Some(new),
            Err(reason) => {
                self.not_sent(client, reason).await;
                None
            }
        }
    }

    /// Our request did not come about, for `reason`. One to our own devices that could not be
    /// sent is open in the SDK (0.21) all the same, which would take the next one for a second
    /// one at the same time and end both. So it is cancelled before this is over, and the
    /// other devices are told as far as that is possible: it may have reached them, and only
    /// the server's answer was lost.
    async fn not_sent(&mut self, client: &Client, reason: String) {
        let mut open = Vec::new();
        if let (Some(own), Target::Own | Target::Device(_)) = (client.user_id(), &self.target) {
            let encryption = client.encryption();
            for flow in self.crypto.asked(own).await {
                open.extend(encryption.get_verification_request(own, &flow).await);
            }
        }
        let cancelling = open.iter().map(VerificationRequest::cancel);
        let telling = rt::timeout(HURRY, futures::future::join_all(cancelling));
        pin_mut!(telling);
        // The SDK marks them as cancelled at the first step, before it sends anything.
        let told = tokio::select! {
            biased;
            _ = &mut telling => true,
            () = std::future::ready(()) => false,
        };
        if !told {
            self.withdrawing.store(true, Ordering::SeqCst);
        }
        self.show(VerifyStage::Cancelled { reason });
        if !told {
            let _ = telling.await;
            self.withdrawing.store(false, Ordering::SeqCst);
        }
    }

    async fn on_request(
        &mut self,
        client: &Client,
        request: &VerificationRequest,
        state: VerificationRequestState,
        sas: &mut Option<SasVerification>,
        sas_changes: &mut Option<SasStream>,
    ) {
        let own_user = request.own_user_id().to_owned();
        match state {
            VerificationRequestState::Created { .. } => self.show(VerifyStage::Waiting),
            VerificationRequestState::Requested {
                other_device_data, ..
            } => {
                self.set_peer(
                    other_device_data.user_id(),
                    &own_user,
                    other_device_data.display_name(),
                    other_device_data.device_id(),
                );
                self.show(VerifyStage::Requested);
            }
            VerificationRequestState::Ready {
                other_device_data, ..
            } => {
                self.set_peer(
                    other_device_data.user_id(),
                    &own_user,
                    other_device_data.display_name(),
                    other_device_data.device_id(),
                );
                if request.we_started() {
                    // Whoever asked begins the comparison, like Element X does.
                    self.show(VerifyStage::Starting);
                    self.begins = true;
                } else {
                    self.show(VerifyStage::Ready);
                }
            }
            VerificationRequestState::Transitioned { verification } => {
                if let Verification::SasV1(new) = verification {
                    self.compare(client, new, sas, sas_changes).await;
                } else {
                    // Only emoji comparison is offered, so this does not happen.
                    let _ = request.cancel().await;
                    self.show(VerifyStage::Cancelled {
                        reason: "The other device chose a method matrix-rat does not support"
                            .to_owned(),
                    });
                }
            }
            // Only the other side said so. Whether anything was verified, the comparison
            // knows: its news end this, and mostly come a moment later.
            VerificationRequestState::Done => {
                self.early = Some(0);
                if let Some(sas) = sas.as_ref() {
                    // `done` and `mac` may arrive in the same sync with `done` first:
                    // feed `done` back right away instead of waiting 250 ms so the verified
                    // device marks the new one trusted and hurries its signature upload.
                    self.catch_up(request, sas).await;
                    return;
                }
                // Of steps that come together only the last is told: the comparison may
                // have begun unseen.
                let begun = client
                    .encryption()
                    .get_verification(request.other_user_id(), request.flow_id())
                    .await;
                if let Some(Verification::SasV1(new)) = begun {
                    self.compare(client, new, sas, sas_changes).await;
                } else {
                    self.show(VerifyStage::Cancelled {
                        reason: "It ended without a comparison on this device, so nothing was \
                                 verified here"
                            .to_owned(),
                    });
                }
            }
            VerificationRequestState::Cancelled(info) => self.show(VerifyStage::Cancelled {
                reason: cancel_reason(info.cancel_code(), info.cancelled_by_us(), self.said_no),
            }),
        }
    }

    /// The comparison `new` has begun: from now on it says how this goes on.
    async fn compare(
        &mut self,
        client: &Client,
        new: SasVerification,
        sas: &mut Option<SasVerification>,
        sas_changes: &mut Option<SasStream>,
    ) {
        // Subscribe first, then handle the current state.
        *sas_changes = Some(Box::pin(new.changes()));
        *sas = Some(new.clone());
        let state = new.state();
        self.on_sas(client, &new, state).await;
    }

    async fn on_sas(&mut self, client: &Client, sas: &SasVerification, state: SasState) {
        let other = sas.other_device();
        self.set_peer(
            sas.other_user_id(),
            sas.own_user_id(),
            other.display_name(),
            other.device_id(),
        );
        // The device as this one's store knows it now: the comparison's copy is a
        // snapshot from its start.
        self.peer_verified = matches!(
            client.encryption().get_device(sas.other_user_id(), other.device_id()).await,
            Ok(Some(device)) if device.is_verified()
        );
        match state {
            SasState::Created { .. } | SasState::Accepted { .. } => {
                self.show(VerifyStage::Starting)
            }
            SasState::Started { .. } => {
                // The other side began the comparison: the user already agreed to verify.
                // Also where ours was the request (`we_started` says no more than that): if
                // both begin, one of the two beginnings counts, and it may be the other one.
                self.show(VerifyStage::Starting);
                if let Err(err) = sas.accept().await {
                    self.fail("accept the emoji comparison", err);
                }
            }
            SasState::KeysExchanged { emojis, decimals } => self.show(VerifyStage::Compare {
                emoji: emojis
                    .map(|sas| {
                        sas.emojis
                            .iter()
                            .map(|e| SasEmoji {
                                symbol: e.symbol.to_owned(),
                                name: e.description.to_owned(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                decimals,
            }),
            // Shown once our confirmation is out (see `answer`), not as it is made.
            SasState::Confirmed => {}
            SasState::Done {
                verified_identities,
                ..
            } if self.own => {
                let own = sas.own_user_id();
                let told = verified_identities
                    .iter()
                    .any(|identity| identity.user_id() == own);
                self.finish_own(client, other.device_id(), told).await;
            }
            SasState::Done {
                verified_identities,
                ..
            } => {
                let user = sas.other_user_id();
                let told = verified_identities
                    .iter()
                    .any(|identity| identity.user_id() == user);
                self.finish(client, user, told).await;
            }
            SasState::Cancelled(info) => self.show(VerifyStage::Cancelled {
                reason: cancel_reason(info.cancel_code(), info.cancelled_by_us(), self.said_no),
            }),
        }
    }

    /// Both of the user's devices have confirmed. That the comparison is over does not say
    /// what came of it: the SDK leaves out an identity the other device did not vouch for
    /// (`told`: it vouched for the account's), and a device that is gone or has other keys by
    /// now. So the store is asked, for a moment: the SDK writes there just after it says that
    /// the comparison is over.
    ///
    /// This device is verified once the other one has signed it, too, which that does when it
    /// hears of our end of the comparison: only then the account's other devices, and other
    /// people, count this one as verified. If the identity is replaced meanwhile, the comparison
    /// confirmed the old one, and the new one's signature does not count.
    async fn finish_own(&mut self, client: &Client, other: &DeviceId, told: bool) {
        let verified = if self.this_device {
            let known = move || async move { own_identity_verified(client).await == Some(true) };
            told && noted(known).await
        } else {
            noted(move || own_device_trusted(client, other)).await
        };
        let mut signature = Signature::There;
        if verified && self.this_device {
            signature = own_signature(client).await;
            if signature == Signature::Missing {
                self.show(VerifyStage::Saving);
                signature = signed_in_time(client, &self.door).await;
            }
        }
        if signature == Signature::Missing {
            tracing::info!("the other device has not signed this one in time");
            self.show(VerifyStage::Unsigned);
            return;
        }
        self.show(if verified && signature == Signature::There {
            VerifyStage::Done
        } else {
            tracing::info!(
                this_device = self.this_device,
                told,
                "a comparison between our own devices verified nothing"
            );
            VerifyStage::Unconfirmed
        });
    }

    /// Both sides have confirmed. Another person counts as verified by our signature on
    /// their identity, which the SDK has made by now but keeps in memory until it is
    /// sent: if matrix-rat ended before, the verification would be lost without a word,
    /// for every device of ours. So it is done once the server shows the signature. Where
    /// the SDK has made none, they are not verified, and the user is told why: among the
    /// reasons is that their device did not vouch for their identity (`told`: it did).
    async fn finish(&mut self, client: &Client, user: &UserId, told: bool) {
        if let Some(why) = no_signature(client, user, told).await {
            let reason = why.reason(&self.peer);
            self.show(VerifyStage::Cancelled { reason });
            return;
        }
        self.show(VerifyStage::Saving);
        let stage = if signature_arrived(client, &self.door, user, &self.hurry).await {
            super::identity::verified_here(client, user).await;
            VerifyStage::Done
        } else {
            tracing::warn!("the signature of a verification did not reach the server in time");
            VerifyStage::Cancelled {
                reason: format!(
                    "You both confirmed, but your server has not stored it yet. Keep matrix-rat \
                     open for a minute; if {} is not shown as verified then, verify again.",
                    self.peer
                ),
            }
        };
        self.show(stage);
    }

    async fn answer(
        &mut self,
        request: &VerificationRequest,
        sas: Option<&SasVerification>,
        answer: Answer,
    ) {
        self.said_no |= matches!(answer, Answer::Cancel | Answer::Mismatch);
        let result = match (answer, sas) {
            (Answer::Accept, _) => request
                .accept_with_methods(vec![VerificationMethod::SasV1])
                .await
                .map_err(|e| ("accept the request", e)),
            (Answer::Start, None) => begin(request)
                .await
                .map_err(|e| ("start the emoji comparison", e)),
            (Answer::Start, Some(_)) => Ok(()),
            (Answer::Match, Some(sas)) => {
                let result = sas.confirm().await.map_err(|e| ("confirm", e));
                // Our confirmation has reached the server; now the other side's MAC
                // (if it has not confirmed yet) and its done are awaited. Only a flow
                // without a request is done as it confirms second; Done follows then.
                if result.is_ok() && !self.done() && !sas.is_done() && !sas.is_cancelled() {
                    self.show(VerifyStage::Confirmed);
                }
                result
            }
            (Answer::Mismatch, Some(sas)) => sas.mismatch().await.map_err(|e| ("cancel", e)),
            (Answer::Match | Answer::Mismatch, None) => Ok(()),
            // Handled by `follow`.
            (Answer::Retry | Answer::Leave, _) => Ok(()),
            (Answer::Cancel, sas) => {
                let result = match sas {
                    Some(sas) if !sas.is_done() => sas.cancel().await,
                    _ => request.cancel().await,
                };
                // The user has moved on: a failure to tell the other side is only
                // logged, not shown.
                if let Err(err) = result {
                    tracing::warn!(flow = self.id, why = %crate::logsafe::kind(&err), "could not send the cancellation");
                }
                Ok(())
            }
        };
        if let Err((what, err)) = result {
            self.fail(what, err);
        }
    }
}

/// Shown where another person was to be verified by a device that is not verified itself:
/// they are verified by the account's identity, which this device has to know for sure.
pub const THIS_DEVICE_FIRST: &str = "This device is not verified, so it cannot verify other \
                                     people yet. Verify it first (Settings → Encryption).";

/// Before each look at what a comparison between our own devices has changed in the store:
/// some four seconds in all.
const LOOKS_FOR_IT: [Duration; 7] = [
    Duration::ZERO,
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Whether `there` holds now or in the next moments.
async fn noted<F: Future<Output = bool>>(there: impl Fn() -> F) -> bool {
    for delay in LOOKS_FOR_IT {
        rt::sleep(delay).await;
        if there().await {
            return true;
        }
    }
    false
}

/// Whether this device knows the account's own identity for sure: it compared it with a
/// device that does, or holds its private key. `None` while the store has none or cannot be
/// read.
pub(super) async fn own_identity_verified(client: &Client) -> Option<bool> {
    let encryption = client.encryption();
    let own = encryption.get_user_identity(client.user_id()?).await;
    own.ok().flatten().map(|own| own.is_verified())
}

/// Whether this device trusts the account's device `device` now.
async fn own_device_trusted(client: &Client, device: &DeviceId) -> bool {
    let Some(own) = client.user_id() else {
        return false;
    };
    matches!(
        client.encryption().get_device(own, device).await,
        Ok(Some(device)) if device.is_verified()
    )
}

/// Why a verification of another person makes no signature of ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoSignature {
    /// This device does not know the account's own identity for sure.
    ThisDevice,
    /// It lacks the key that signs people.
    Keys,
    /// The person has no identity that could be signed.
    Theirs,
    /// Their device did not say which one it is: it does not know it for sure itself.
    TheirDevice,
}

impl NoSignature {
    /// What the popup says when both sides have confirmed.
    fn reason(self, peer: &str) -> String {
        match self {
            Self::ThisDevice => format!(
                "You both confirmed, but this device is not verified, so {peer} does not count \
                 as verified. Verify this device first, then them again."
            ),
            Self::Keys => format!(
                "You both confirmed, but this device lacks your signing keys, so {peer} does \
                 not count as verified. Get the keys first (Settings → Encryption), then verify \
                 them again."
            ),
            Self::Theirs => format!(
                "You both confirmed, but {peer} has no encryption identity yet, so only the \
                 device they used counts as verified."
            ),
            Self::TheirDevice => format!(
                "You both confirmed, but the device {peer} used is not verified itself, so they \
                 do not count as verified. Once they have verified it, verify each other again."
            ),
        }
    }
}

/// Whether anything keeps a verification of `user` from making a signature of ours that can
/// be seen: they have an identity, which their device vouched for (`told`), and this device has
/// the key that signs people and trusts its own identity.
async fn no_signature(client: &Client, user: &UserId, told: bool) -> Option<NoSignature> {
    let encryption = client.encryption();
    if own_identity_verified(client).await != Some(true) {
        return Some(NoSignature::ThisDevice);
    }
    let status = encryption.cross_signing_status().await;
    if !status.is_some_and(|status| status.has_user_signing) {
        return Some(NoSignature::Keys);
    }
    match encryption.get_user_identity(user).await {
        // (Whoever is verified already stays it.)
        Ok(Some(theirs)) if told || theirs.is_verified() => None,
        Ok(Some(_)) => Some(NoSignature::TheirDevice),
        _ => Some(NoSignature::Theirs),
    }
}

/// How long the server has to show our signature of a person.
const STORED: Duration = Duration::from_secs(25);

/// Asks the server for the identity of `user` until our signature is on it, for as long
/// as [`STORED`]. This also teaches this device's own store that they are verified: the
/// SDK goes by what the server answers here, too.
async fn signature_arrived(client: &Client, door: &Door, user: &UserId, hurry: &Notify) -> bool {
    let asking = async {
        for delay in [0, 200, 400, 800, 1600, 3000, 6000, 8000] {
            rt::sleep(Duration::from_millis(delay)).await;
            let answer = door.ask_for_identity_whenever(client, user, HURRY).await;
            if matches!(answer, Ok(Some(them)) if them.is_verified()) {
                return true;
            }
            // The last nudge was for a step of the other side; the signature may have been
            // queued after it (`Flow::catch_up`).
            hurry.notify_one();
        }
        false
    };
    rt::timeout(STORED, asking).await.unwrap_or(false)
}

/// Sends a verification request to all of the user's other devices.
async fn request_own(client: &Client) -> Result<VerificationRequest, String> {
    let encryption = client.encryption();
    let user_id = client
        .user_id()
        .ok_or_else(|| "Not logged in".to_owned())?
        .to_owned();
    let identity = encryption
        .get_user_identity(&user_id)
        .await
        .map_err(|err| could_not("read the encryption store", &err))?
        .ok_or_else(|| {
            "Your account has no cross-signing keys yet, so there is nothing to verify against"
                .to_owned()
        })?;
    if !own_devices(client).await.1 {
        let recovery = recovery_here(client).await;
        return Err(if recovery == RecoveryStatus::NeedsKey {
            "None of your other devices can verify this one. Use your recovery key instead."
        } else {
            "None of your other devices can verify this one, and there is no recovery key \
             to enter."
        }
        .to_owned());
    }
    identity
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .map_err(|err| could_not("send the request", &err))
}

/// What another device of the user's is called, as far as this one knows it.
async fn name_of(client: &Client, device_id: &DeviceId) -> Option<String> {
    let encryption = client.encryption();
    let device = encryption.get_device(client.user_id()?, device_id).await;
    let device = device.ok()??;
    Some(device_label(device.display_name(), device_id))
}

/// Sends a verification request to one of the user's devices. Returns it with a name
/// for that device.
async fn request_device(
    client: &Client,
    device_id: &DeviceId,
) -> Result<(VerificationRequest, String), String> {
    let user_id = client
        .user_id()
        .ok_or_else(|| "Not logged in".to_owned())?
        .to_owned();
    if client.device_id() == Some(device_id) {
        return Err("That is this device".to_owned());
    }
    let device = client
        .encryption()
        .get_device(&user_id, device_id)
        .await
        .map_err(|err| could_not("read the encryption store", &err))?
        .ok_or_else(|| {
            "That session has no encryption keys (or they are not known here yet), so it \
             cannot be verified"
                .to_owned()
        })?;
    let label = device_label(device.display_name(), device_id);
    let request = device
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .map_err(|err| could_not("send the request", &err))?;
    Ok((request, label))
}

/// How long someone has to accept the invitation to the chat they are to be verified in: as
/// long as the SDK waits for the answer to a request.
const JOIN_WITHIN: Duration = Duration::from_secs(10 * 60);
/// How often the server is asked whether they did while there is no news of the chat, and
/// how often at most when there is.
const JOIN_LOOK_AGAIN: Duration = Duration::from_secs(10);
const JOIN_AT_MOST_EVERY: Duration = Duration::from_secs(1);
/// Before each look at who is in a chat ([`know_member`]): a server may take a moment to
/// list somebody it was just told to invite.
const KNOW_MEMBER_PAUSES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_secs(1),
];

/// `work`'s output, or the reason to end as soon as the user cancels: `work` does not even
/// begin if they already have. (No other answer means anything before the request is out.)
async fn unless_cancelled<T>(
    answers: &mut UnboundedReceiver<Answer>,
    work: impl Future<Output = T>,
) -> Result<T, String> {
    pin_mut!(work);
    loop {
        tokio::select! {
            biased;
            answer = answers.recv() => {
                if matches!(answer, None | Some(Answer::Cancel | Answer::Leave)) {
                    return Err("You cancelled the verification".to_owned());
                }
            }
            done = &mut work => return Ok(done),
        }
    }
}

/// What the user wanted, for the words of why it came to nothing.
const ASK: &str = "send the verification request";

/// The cryptographic identity of another person as their server has it now, and with it
/// their devices: the SDK drops the answer of a device it does not know without a word.
pub(super) async fn identity_of(
    client: &Client,
    door: &Door,
    user_id: &UserId,
) -> Result<UserIdentity, String> {
    let asking = door.ask_for_identity(client, user_id, Duration::from_secs(15));
    let identity = asking.await.map_err(|unsaid| match unsaid {
        Unsaid::Blocked(blocked) => format!("Could not {ASK}: {blocked}"),
        Unsaid::Late => "Looking up that user's encryption keys timed out.".to_owned(),
        Unsaid::Failed(err) => could_not("fetch that user's encryption keys", &err),
    })?;
    identity.ok_or_else(|| {
        "That user has no encryption keys yet, so there is nothing to verify.".to_owned()
    })
}

/// How `user_id` stands to `room`, as the server has it now; `None` if they never had to do
/// with it.
async fn membership(room: &Room, user_id: &UserId) -> Result<Option<MembershipState>, Why> {
    match on_server::member(room, user_id, requests::STEP).await {
        Ok(content) => match content.deserialize() {
            Ok(content) => Ok(Some(content.membership)),
            Err(err) => Err(crate::logsafe::kind(&err)),
        },
        Err(NoState::NotThere(_)) => Ok(None),
        Err(no) => Err(no.why()),
    }
}

/// Has the SDK fetch who is in `room` until it knows `user_id` to be.
///
/// It gives the key of a message to the members it knows. Of a room just made it may know
/// too few and take them for all: the server tells of the room before everybody is invited,
/// and a list fetched in that moment counts as the whole one. The person missing in it could
/// read nothing sent there, and would be invited a second time, which the server refuses.
pub(super) async fn know_member(room: &Room, user_id: &UserId, door: &Door) {
    let known = rt::timeout(requests::STEP, async {
        for pause in KNOW_MEMBER_PAUSES {
            rt::sleep(pause).await;
            room.mark_members_missing();
            if let Err(unsaid) = door.load_members(room, requests::STEP).await {
                tracing::warn!(
                    why = %unsaid.why(),
                    "could not fetch the members of a direct chat"
                );
                // Nobody asks behind the write fence, however long this would wait.
                if matches!(unsaid, Unsaid::Blocked(_)) {
                    return false;
                }
            }
            if let Ok(Some(member)) = room.get_member_no_sync(user_id).await
                && matches!(
                    member.membership(),
                    MembershipState::Join | MembershipState::Invite
                )
            {
                return true;
            }
        }
        false
    })
    .await;
    if known.is_err() {
        tracing::warn!(
            why = %crate::logsafe::TIMED_OUT,
            "could not fetch the members of a direct chat"
        );
    }
    if !matches!(known, Ok(true)) {
        // Whoever sends next asks once more.
        room.mark_members_missing();
    }
}

/// Whether asking this account's other devices for message keys can be of use. The SDK
/// asks while one of them is verified from here (`should_request_key` in
/// matrix-sdk-crypto 0.21), also when that is only the stored device that catches
/// messages while nobody is logged in ([`super::dehydrated`]). That one never answers, so
/// for it alone no request has to hurry.
pub(super) async fn can_ask_for_keys(client: &Client) -> bool {
    let (Some(user_id), Some(own)) = (client.user_id(), client.device_id()) else {
        return false;
    };
    client
        .encryption()
        .get_user_devices(user_id)
        .await
        .is_ok_and(|devices| {
            devices
                .devices()
                .any(|d| d.device_id() != own && !d.is_dehydrated() && d.is_verified())
        })
}

/// How many devices this account has, and whether another one is cross-signed, so it
/// can vouch for this one. The stored device that catches messages is neither.
pub(super) async fn own_devices(client: &Client) -> (usize, bool) {
    let (Some(user_id), Some(own)) = (client.user_id(), client.device_id()) else {
        return (0, false);
    };
    match client.encryption().get_user_devices(user_id).await {
        Ok(devices) => {
            let devices: Vec<_> = devices.devices().filter(|d| !d.is_dehydrated()).collect();
            let other = devices
                .iter()
                .any(|d| d.device_id() != own && d.is_cross_signed_by_owner());
            (devices.len(), other)
        }
        Err(_) => (0, false),
    }
}

fn device_label(name: Option<&str>, device: &DeviceId) -> String {
    // The id is the other side's to choose too: any string the server passes on.
    let device = sanitize_line(device.as_str());
    match name.map(sanitize_line).filter(|n| !n.trim().is_empty()) {
        Some(name) => format!("{name} ({device})"),
        None => device,
    }
}

/// "Could not …: …" for the user, in words of ours ([`Why::in_words`]). The log gets the kind.
///
/// [`Why::in_words`]: crate::logsafe::Why::in_words
fn could_not(what: &'static str, err: &(dyn std::error::Error + 'static)) -> String {
    let why = crate::logsafe::kind(err);
    tracing::warn!(%why, "verification: could not {what}");
    format!("Could not {what}: {}", why.in_words())
}

/// Shown when a request is over here because it was answered on another device.
const ANSWERED_ELSEWHERE: &str = "Another of your devices answered the request";

/// The request came from the other side, and this device has not answered it: it takes no part
/// in the verification.
fn unanswered(request: &VerificationRequest) -> bool {
    !request.we_started() && matches!(request.state(), VerificationRequestState::Requested { .. })
}

/// Shown when the SDK ended a request because there was another one with the same person or
/// between the same devices.
const TWO_AT_ONCE: &str = "There were two requests at the same time, and they ended each other. \
                           Ask again, on one side only.";

/// `said_no`: the user ended it here. If it was ended here and not by them, the SDK (0.21) did
/// that, as it does with two requests at once.
fn cancel_reason(code: &CancelCode, by_us: bool, said_no: bool) -> String {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma CancelCode")]
    match code {
        CancelCode::Timeout => "Timed out: nobody answered in time".to_owned(),
        CancelCode::User if !by_us => "The other side cancelled the verification".to_owned(),
        CancelCode::User if said_no => "You cancelled the verification".to_owned(),
        CancelCode::User => TWO_AT_ONCE.to_owned(),
        CancelCode::MismatchedSas => {
            "The emoji did not match. Nothing was verified; if this keeps happening, \
             someone may be interfering."
                .to_owned()
        }
        CancelCode::Accepted => ANSWERED_ELSEWHERE.to_owned(),
        CancelCode::KeyMismatch | CancelCode::UserMismatch | CancelCode::MismatchedCommitment => {
            "The keys of the two sides did not fit together. Nothing was verified; if this \
             keeps happening, someone may be interfering."
                .to_owned()
        }
        CancelCode::UnknownMethod => {
            "The other app cannot compare emoji. Nothing was verified.".to_owned()
        }
        CancelCode::UnknownTransaction => {
            "The other side does not know of this verification any more. Verify again.".to_owned()
        }
        // What the other app wrote about it, or the SDK, is for programmers.
        _ => "The two apps did not understand each other. Nothing was verified; verify again."
            .to_owned(),
    }
}

// ----- the status watcher -------------------------------------------------------------

/// Whether this device is verified, for a loop that turns for other things too, polled
/// only when it woke: an eyeball subscriber, which keeps a waker on every poll that
/// finds nothing new until the state changes (`wakers`).
fn verification_states(
    encryption: &matrix_sdk::encryption::Encryption,
) -> crate::wakers::Woken<impl Stream<Item = VerificationState> + use<>> {
    crate::wakers::Woken::new(encryption.verification_state())
}

/// Recovery's state, for a loop that turns for other things too (the session loop and
/// [`watch_security`]), polled only when it woke: an eyeball subscriber, as
/// [`verification_states`] says.
pub(super) fn recovery_states(
    encryption: &matrix_sdk::encryption::Encryption,
) -> crate::wakers::Woken<impl Stream<Item = matrix_sdk::encryption::recovery::RecoveryState> + use<>>
{
    crate::wakers::Woken::new(encryption.recovery().state_stream())
}

/// Sends [`Security`] at the start and whenever it changes, for the whole session.
async fn watch_security(
    client: Client,
    door: Door,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    askable: Arc<AtomicBool>,
    own_keys: own_keys::Found,
) {
    let Some(user_id) = client.user_id().map(ToOwned::to_owned) else {
        return;
    };
    let encryption = client.encryption();
    // Polled on every turn (each change of anyone's devices is one), these kept a waker
    // more each time for the whole session; now only when they woke.
    let mut verification = verification_states(&encryption);
    let mut recovery = recovery_states(&encryption);
    let backup = encryption.backups().state_stream();
    let devices = encryption.devices_stream().await.ok();
    let identities = encryption.user_identities_stream().await.ok();
    pin_mut!(backup);
    let mut devices = devices.map(Box::pin);
    let mut identities = identities.map(Box::pin);

    let mut checks = IdentityChecks::default();
    let mut last = None;
    loop {
        let mut now = security(&client, &door, &user_id, &mut checks).await;
        now.own_keys = own_keys.get();
        askable.store(can_ask_for_keys(&client).await, Ordering::Relaxed);
        if last != Some(now) {
            tracing::info!(?now, "encryption status");
            let _ = events.send(MatrixEvent::Security(now));
            last = Some(now);
        }
        // Wait for anything that may have changed it.
        tokio::select! {
            Some(_) = verification.next() => {}
            Some(_) = recovery.next() => {}
            Some(_) = backup.next() => {}
            Some(updates) = async {
                match devices.as_mut() {
                    Some(stream) => stream.next().await,
                    None => pending().await,
                }
            } => {
                if !updates.new.contains_key(&user_id) && !updates.changed.contains_key(&user_id) {
                    continue;
                }
            }
            Some(updates) = async {
                match identities.as_mut() {
                    Some(stream) => stream.next().await,
                    None => pending().await,
                }
            } => {
                if !updates.new.contains_key(&user_id) && !updates.changed.contains_key(&user_id) {
                    continue;
                }
            }
            _ = refresh.notified() => {}
            () = rt::sleep(ASK_AGAIN), if checks.unasked => {}
        }
    }
}

/// While the server does not answer which identity the account has, it is asked again this
/// often: nothing else may come that says so.
const ASK_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 30_000 });

/// What the server said about the account's cross-signing identity.
#[derive(Default)]
struct IdentityChecks {
    /// The account has none.
    confirmed_missing: bool,
    /// The identity this device created is on the server.
    published: bool,
    /// This device is verified, and whatever was made here is not marked as
    /// [`UNPUBLISHED`] any more.
    out: bool,
    /// The server did not answer which identity the account has.
    unasked: bool,
}

/// Whether the server has the account's cross-signing identity. Asked directly, because
/// the SDK keeps an identity it created locally even when the upload failed (a server
/// that wants a password, and the user gave none).
async fn identity_published(client: &Client, user_id: &UserId) -> matrix_sdk::Result<bool> {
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
pub(super) async fn own_identity_replaced(client: &Client) -> bool {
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

/// How this device stands, now that the account's identity has signed it: that counts once
/// the identity itself is verified here. Unknown while the store does not say.
async fn signed_device(client: &Client) -> DeviceTrust {
    match own_identity_verified(client).await {
        Some(true) => DeviceTrust::Verified,
        Some(false) => DeviceTrust::Unverified,
        None => DeviceTrust::Unknown,
    }
}

/// Whether the account has an identity, where none is marked as [`UNPUBLISHED`]. `holds_keys`:
/// this device has the signing keys of one, and is not signed by it.
async fn known_identity(
    client: &Client,
    door: &Door,
    user_id: &UserId,
    holds_keys: bool,
    checks: &mut IdentityChecks,
) -> Identity {
    let encryption = client.encryption();
    match encryption.get_user_identity(user_id).await {
        // Made here but maybe never uploaded, by an earlier matrix-rat that did not mark it:
        // only the server can tell.
        Ok(Some(_)) if holds_keys && !checks.published => {
            match identity_published(client, user_id).await {
                Ok(true) => {
                    checks.published = true;
                    Identity::Present
                }
                Ok(false) => Identity::Missing,
                // Offline: believe the store.
                Err(_) => Identity::Present,
            }
        }
        Ok(Some(_)) => {
            checks.confirmed_missing = false;
            Identity::Present
        }
        Ok(None) if checks.confirmed_missing => Identity::Missing,
        // Not known locally (yet): ask the server. (Behind the write fence that waits: nothing else
        // comes after it that would have this looked at again.)
        Ok(None) => match door
            .ask_for_identity_whenever(client, user_id, BOTH_TRIES)
            .await
        {
            Ok(Some(_)) => Identity::Present,
            Ok(None) => {
                checks.confirmed_missing = true;
                Identity::Missing
            }
            Err(_) => {
                checks.unasked = true;
                Identity::Unknown
            }
        },
        Err(_) => Identity::Unknown,
    }
}

async fn security(
    client: &Client,
    door: &Door,
    user_id: &UserId,
    checks: &mut IdentityChecks,
) -> Security {
    let encryption = client.encryption();
    let device = match encryption.get_own_device().await {
        Ok(Some(device)) if device.is_cross_signed_by_owner() => signed_device(client).await,
        Ok(Some(_)) => DeviceTrust::Unverified,
        _ => match encryption.verification_state().get() {
            VerificationState::Verified => signed_device(client).await,
            VerificationState::Unverified => DeviceTrust::Unverified,
            VerificationState::Unknown => DeviceTrust::Unknown,
        },
    };
    let cross_signing = client.encryption().cross_signing_status().await;
    let mut signing_keys = cross_signing
        .as_ref()
        .is_some_and(|status| status.has_self_signing && status.has_user_signing);
    let mut master_key = cross_signing.is_some_and(|status| status.has_master);
    // An identity made here may never have got out: only the server can tell. A device can be
    // signed by it all the same, since the keys of one that was not known there yet go up on
    // their own.
    let to_ask = match device {
        DeviceTrust::Verified => !checks.out,
        DeviceTrust::Unverified | DeviceTrust::Unknown => signing_keys && !checks.published,
    };
    let made = if to_ask {
        made_here(client, door).await
    } else {
        Ok(None)
    };
    checks.unasked = made.is_err();
    let device = match (&made, device) {
        (Ok(None | Some(OnServer::Ours)), DeviceTrust::Verified) => {
            checks.out = true;
            device
        }
        (Ok(Some(OnServer::Nothing | OnServer::Another)), DeviceTrust::Verified) => {
            DeviceTrust::Unverified
        }
        (Err(_), DeviceTrust::Verified) => DeviceTrust::Unknown,
        (_, DeviceTrust::Unverified | DeviceTrust::Unknown) => device,
    };
    let identity = match made {
        Ok(Some(OnServer::Nothing)) => Identity::Missing,
        Ok(Some(OnServer::Ours)) => {
            checks.published = true;
            Identity::Present
        }
        Ok(Some(OnServer::Another)) => {
            // The keys here are those of the one that was made here.
            (signing_keys, master_key) = (false, false);
            Identity::Present
        }
        Err(_) => Identity::Unknown,
        Ok(None) => {
            let holds_keys = signing_keys && device != DeviceTrust::Verified;
            known_identity(client, door, user_id, holds_keys, checks).await
        }
    };
    let backup = match encryption.backups().state() {
        BackupState::Unknown => BackupStatus::Inactive,
        BackupState::Creating | BackupState::Enabling | BackupState::Resuming => {
            BackupStatus::Enabling
        }
        BackupState::Downloading => BackupStatus::Downloading,
        BackupState::Enabled => BackupStatus::Enabled,
        BackupState::Disabling => BackupStatus::Disabling,
    };
    let (devices, other_devices) = own_devices(client).await;
    Security {
        device,
        identity,
        replaced: identity == Identity::Present && own_identity_replaced(client).await,
        signing_keys,
        master_key,
        other_devices,
        devices,
        recovery: recovery_here(client).await,
        backup,
        // (Not this one's to know: see `watch_security`.)
        own_keys: OwnKeys::There,
    }
}

/// The recovery state as the SDK keeps it, except that "incomplete" with every secret
/// it counts here after all (all the cross-signing keys, and the backup in use) is
/// ready. The SDK works the state out with requests to the server and sets what it
/// found when they end, so one begun before a recovery ended can land after the
/// recovery's own and put back its stale "incomplete" (matrix-sdk's
/// `Recovery::update_recovery_state`; a key query of this account, which the
/// recovery's signing of this device sets off, begins one), and that stays until
/// something else works it out again: the recovery key would be asked for again.
pub(super) async fn recovery_here(client: &Client) -> RecoveryStatus {
    let encryption = client.encryption();
    let status = recovery_status(encryption.recovery().state());
    if status == RecoveryStatus::NeedsKey
        && encryption
            .cross_signing_status()
            .await
            .is_some_and(|status| status.is_complete())
        && encryption.backups().are_enabled().await
    {
        return RecoveryStatus::Ready;
    }
    status
}

/// What the app is told of recovery, to ask for the recovery key by itself: as
/// [`recovery_here`], but nothing is asked for while the account's identity is one that took
/// the place of the one this device had verified. Then the way on is to look at who replaced
/// it, and the key the user has may belong to the identity before.
pub(super) async fn recovery_to_ask(client: &Client) -> RecoveryStatus {
    let status = recovery_here(client).await;
    if status == RecoveryStatus::NeedsKey && own_identity_replaced(client).await {
        return RecoveryStatus::Unknown;
    }
    status
}

#[cfg(test)]
pub(super) mod on_a_server;

#[cfg(test)]
pub(super) mod tests;
