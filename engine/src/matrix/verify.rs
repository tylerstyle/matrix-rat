//! Device verification (emoji comparison) and the encryption status of this device.
//!
//! The worker owns every SDK object here. The UI sees plain data: [`Security`] whenever the status
//! changes, and a [`VerifyUpdate`] whenever a running verification moves on. One verification runs
//! at a time; each gets a number (`flow`) that the UI quotes back.
//!
//! In the order to read them:
//!
//! | File | Holds |
//! |---|---|
//! | `verifier.rs` | the [`Verifier`] of a session: what it listens to, its tasks, the app's commands, its end |
//! | `incoming.rs` | requests of others: which ones count, and what becomes of them |
//! | `late.rs` | steps that could not be read when they came, handed on once their key is there |
//! | `elsewhere.rs` | requests that another device of ours has answered |
//! | `flow.rs` | one verification from its request to its end; asking and comparing are in `flow/` |
//! | `signature.rs` | what a comparison leaves behind: whose signature is there, or why none is |
//! | `signing_keys.rs` | the account's private keys, which the other device sends afterwards |
//! | `own_identity.rs` | the account's identity: making it, and which one the server has |
//! | `status.rs` | the task that tells the app how things stand, and recovery as this device has it |
//! | `hurry.rs` | getting on its way what the SDK has queued |
//!
//! Tests that need two devices are in `own.rs`, with a small server of their own, and in
//! `on_a_server.rs`, against a real one.
//!
//! Here: what the UI sees, and the [`Verifier`] with what its parts share.

mod elsewhere;
mod flow;
mod hurry;
mod incoming;
mod late;
#[cfg(all(test, not(target_family = "wasm")))]
mod own;
mod own_identity;
mod signature;
mod signing_keys;
mod status;
mod verifier;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::event_handler::EventHandlerHandle;
use matrix_sdk::ruma::OwnedUserId;
use matrix_sdk::ruma::events::AnyMessageLikeEvent;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::crypto_handle::CryptoHandle;
use super::direct::Door;
use super::own_keys::{self, OwnKeys};
use super::own_lists::DirectChats;
use super::sync_back::SyncBack;
use super::{RecoveryStatus, Secret};
use crate::rt::{JoinHandle, JoinSet};
use elsewhere::Elsewhere;
use hurry::KeyRequestWakes;
use incoming::Looks;

pub use flow::asking::THIS_DEVICE_FIRST;
#[cfg(test)]
pub(super) use flow::asking::identity_of;
pub(super) use flow::asking::know_member;
#[cfg(test)]
pub(super) use hurry::can_ask_for_keys;
pub use own_identity::SET_UP_ELSEWHERE;
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) use own_identity::set_up_cross_signing;
pub(super) use own_identity::{
    OnServer, identity_is_out, identity_not_made, making_identity, on_server,
    own_identity_replaced, own_identity_verified,
};
#[cfg(test)]
pub(super) use status::own_devices;
pub(super) use status::{recovery_here, recovery_states, recovery_to_ask};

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
    ///
    /// [`UNPUBLISHED`]: own_identity::UNPUBLISHED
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
    ///
    /// [`HURRY`]: hurry::HURRY
    withdrawing: Arc<AtomicBool>,
    task: JoinHandle<()>,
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
    /// Tells the status watcher that the sync is back.
    sync_back: SyncBack,
    /// Rations the wakes made for messages that cannot be decrypted.
    key_wakes: Arc<Mutex<KeyRequestWakes>>,
    /// Has the SDK send what it queued; see [`send_queued`](hurry::send_queued).
    hurry: Arc<Notify>,
    /// Schedule used by [`await_signing_keys`]; defaults to [`KEY_WAIT`](signing_keys::KEY_WAIT).
    ///
    /// [`await_signing_keys`]: signing_keys::await_signing_keys
    #[cfg(test)]
    key_wait: &'static [(Duration, bool)],
}

/// "Could not …: …" for the user, in words of ours ([`Why::in_words`]). The log gets the kind.
///
/// [`Why::in_words`]: crate::logsafe::Why::in_words
fn could_not(what: &'static str, err: &(dyn std::error::Error + 'static)) -> String {
    let why = crate::logsafe::kind(err);
    tracing::warn!(%why, "verification: could not {what}");
    format!("Could not {what}: {}", why.in_words())
}

#[cfg(test)]
pub(super) mod on_a_server;

#[cfg(test)]
mod tests;
