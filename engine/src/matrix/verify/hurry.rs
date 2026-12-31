//! Getting on its way what the SDK has queued: its answers to steps of a verification in a chat,
//! and its requests for the keys of new messages. Both would wait for the next request of the
//! encryption sync, up to 30 seconds. An empty message to this very device ends that wait
//! ([`send_queued`]); how often that may happen for messages that cannot be read is rationed
//! ([`KeyRequestWakes`]).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::RequestConfig;
use matrix_sdk::ruma::TransactionId;
use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Request as SendToDevice;
use matrix_sdk::ruma::events::room::encrypted::{EncryptedEventScheme, RoomEncryptedEventContent};
use matrix_sdk::ruma::events::{AnyToDeviceEventContent, ToDeviceEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::to_device::DeviceIdOrAllDevices;
use tokio::sync::Notify;

use crate::rt;
use crate::time::Instant;

/// A message that cannot be decrypted counts as new if it was sent this recently.
/// Anything older is history (a room being loaded, a backlog after a pause): its key
/// request may wait the 30 seconds. The time is the sender's server's, so the window
/// reaches as far ahead as back ([`within`]): a message stamped up to two minutes
/// into the future by a clock that runs fast still counts as new.
///
/// [`within`]: super::incoming::within
pub(super) const UTD_FRESH_MS: u64 = 2 * 60 * 1000;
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
pub(super) struct KeyRequestWakes {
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
    pub(super) fn new(now: Instant) -> Self {
        Self {
            live_since: None,
            seen: VecDeque::new(),
            ration: WAKE_BURST,
            counted: now,
        }
    }

    pub(super) fn caught_up(&mut self, now: Instant) {
        self.live_since.get_or_insert(now);
    }

    /// A message of megolm session `session` could not be decrypted; `fresh` if it
    /// was sent just now, `askable` if the SDK can have queued a request for its key.
    /// Whether to wake for it.
    pub(super) fn allow(
        &mut self,
        now: Instant,
        session: &str,
        fresh: bool,
        askable: bool,
    ) -> bool {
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
pub(super) fn megolm_session(content: &RoomEncryptedEventContent) -> Option<&str> {
    if let EncryptedEventScheme::MegolmV1AesSha2(megolm) = &content.scheme {
        Some(&megolm.session_id)
    } else {
        None
    }
}

/// How long one nudge may take: a late one is worth nothing.
pub(super) const HURRY: Duration = Duration::from_secs(10);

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
///
/// `bound`: [`HURRY`], shorter in a test. It is the browser's only bound (its SDK applies
/// no request timeout); natively the request's own timeout ends it too.
pub(super) async fn send_queued(client: Client, wake: Arc<Notify>, bound: Duration) {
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

/// Whether asking this account's other devices for message keys can be of use. The SDK
/// asks while one of them is verified from here (`should_request_key` in
/// matrix-sdk-crypto 0.21), also when that is only the stored device that catches
/// messages while nobody is logged in ([`crate::matrix::dehydrated`]). That one never answers, so
/// for it alone no request has to hurry.
pub(in crate::matrix) async fn can_ask_for_keys(client: &Client) -> bool {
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

#[cfg(test)]
mod tests;
