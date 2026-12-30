//! Device verification (emoji comparison) and the encryption status of this device.
//!
//! The worker owns every SDK object here. The UI sees plain data: [`Security`] whenever
//! the status changes, and a [`VerifyUpdate`] whenever a running verification moves on.
//! One verification runs at a time; each gets a number (`flow`) that the UI quotes back.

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

use std::future::{Future, pending};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::event_handler::{EventHandlerHandle, RawEvent};
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::room::message::OriginalSyncRoomMessageEvent;
use matrix_sdk::ruma::events::secret::send::ToDeviceSecretSendEvent;
use matrix_sdk::ruma::events::{AnyMessageLikeEvent, AnySyncMessageLikeEvent, MessageLikeEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedUserId};
use matrix_sdk::{Client, Room, SendOutsideWasm};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::crypto_handle::CryptoHandle;
use super::direct::Door;
use super::own_keys::{self, OwnKeys};
use super::own_lists::DirectChats;
use super::{MatrixEvent, RecoveryStatus, Secret};
use crate::rt::{self, JoinHandle, JoinSet};
use crate::time::Instant;
use elsewhere::Elsewhere;
use flow::Target;
use hurry::{HURRY, KeyRequestWakes, UTD_FRESH_MS, megolm_session, send_queued};
use incoming::{Looks, addressed_to, in_room_step, is_fresh, within};
use own_identity::{own_identity_there, refresh_own_keys, set_up};
#[cfg(test)]
use signing_keys::KEY_WAIT;
use status::watch_security;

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
    /// Rations the wakes made for messages that cannot be decrypted.
    key_wakes: Arc<Mutex<KeyRequestWakes>>,
    /// Has the SDK send what it queued; see [`send_queued`].
    hurry: Arc<Notify>,
    /// Schedule used by [`await_signing_keys`]; defaults to [`KEY_WAIT`].
    ///
    /// [`await_signing_keys`]: signing_keys::await_signing_keys
    #[cfg(test)]
    key_wait: &'static [(Duration, bool)],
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
    ///
    /// [`await_signing_keys`]: signing_keys::await_signing_keys
    fn keys_may_come(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.awaits_keys.load(Ordering::SeqCst))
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

impl Drop for Verifier {
    fn drop(&mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            running.task.abort();
        }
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

#[cfg(test)]
pub(super) mod on_a_server;

#[cfg(test)]
pub(super) mod tests;
