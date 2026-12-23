//! Emptying the stored device: every event it holds is read, and the message keys in them
//! are saved with ours.
//!
//! matrix-sdk 0.21's own `rehydrate` is not used: it writes each key it finds over the
//! one we have, without the comparison a key from the sync or an import goes through, so
//! that a copy that starts later would take away messages this device could read
//! (`dehydrated_sdk` shows it). Here the stored device is opened next to an [`OlmMachine`]
//! that lives in memory and is gone afterwards; what it finds is compared with our store
//! and only then saved ([`merged`]).
//!
//! What is held in memory meanwhile (the opened device, its keys) is given back with
//! [`Drain`]. Not all of it is wiped then. The key that opened the device and the message
//! keys in the SDK's own types are. But both machines keep what they know in the SDK's
//! `MemoryStore`, which holds the private keys of the opened device, its sessions with the
//! senders and the message keys it found as plain strings (serialised, not encrypted) and
//! does not overwrite them. They stay in freed memory until something else is put there,
//! and we cannot reach them to do it. They never go to disk from here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::event_cache::DecryptionRetryRequest;
use matrix_sdk::ruma::api::client::dehydrated_device::{DehydratedDeviceData, get_events};
use matrix_sdk::ruma::events::AnyToDeviceEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedDeviceId, OwnedRoomId};
use matrix_sdk_base::crypto::dehydrated_devices::RehydratedDevice;
use matrix_sdk_base::crypto::olm::InboundGroupSession;
use matrix_sdk_base::crypto::store::types::DehydratedDeviceKey;
use matrix_sdk_base::crypto::store::{DynCryptoStore, IntoCryptoStore, MemoryStore};
use matrix_sdk_base::crypto::vodozemac::megolm::SessionOrdering;
use matrix_sdk_base::crypto::{DecryptionSettings, OlmMachineBuilder, TrustRequirement};

use super::Stopped;
use crate::matrix::crypto_handle::OpenCrypto;
use crate::rt;
use crate::time::Instant;

/// What emptying a stored device may cost.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// One request.
    pub(super) request: Duration,
    /// All of it.
    pub(super) whole: Duration,
    /// How many events are taken; the SDK's bound.
    pub(super) events: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request: crate::matrix::requests::STEP,
            whole: Duration::from_secs(60 * 60),
            events: 100_000,
        }
    }
}

/// The device the server keeps for the account.
pub(super) struct Stored {
    pub(super) id: OwnedDeviceId,
    pub(super) data: Raw<DehydratedDeviceData>,
}

/// How far it got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Count {
    /// Events read.
    pub(super) events: usize,
    /// Message keys that were new here, or better than ours.
    pub(super) keys: usize,
}

/// A stored device, opened, on its way to being emptied.
pub(super) struct Drain<'a> {
    client: &'a Client,
    ours: OpenCrypto<'a>,
    device: OwnedDeviceId,
    opened: RehydratedDevice,
    /// Where `opened` puts the keys it finds.
    found: Arc<DynCryptoStore>,
    /// How far the server's list was read.
    cursor: Option<String>,
    limits: Limits,
    since: Instant,
    count: Count,
}

/// The keys of one answer of the server, by room and session.
type Batch = BTreeMap<(OwnedRoomId, String), InboundGroupSession>;

impl<'a> Drain<'a> {
    /// Opens `stored` with `key` ([`Stopped::Locked`] if it does not fit).
    pub(super) async fn open(
        client: &'a Client,
        ours: OpenCrypto<'a>,
        stored: &Stored,
        key: &DehydratedDeviceKey,
        limits: Limits,
    ) -> Result<Self, Stopped> {
        let (Some(user), Some(device)) = (client.user_id(), client.device_id()) else {
            return Err(Stopped::Failed);
        };
        let found = MemoryStore::new().into_crypto_store();
        // Not this device's machine: one of the same name that knows nothing.
        let machine = OlmMachineBuilder::new(user, device)
            .with_crypto_store(found.clone())
            .build()
            .await
            .map_err(|err| Stopped::failed("could not make room for a stored device", &err))?;
        let opened = machine
            .dehydrated_devices()
            .rehydrate(key, &stored.id, stored.data.clone())
            .await
            .map_err(|_| Stopped::Locked)?;
        Ok(Self {
            client,
            ours,
            device: stored.id.clone(),
            opened,
            found,
            cursor: None,
            limits,
            since: Instant::now(),
            count: Count::default(),
        })
    }

    pub(super) fn count(&self) -> Count {
        self.count
    }

    /// Reads on until the server has nothing more. `tell` hears of every answer that was
    /// saved.
    ///
    /// Called again, it reads what came since: from the last answer on, or from the front
    /// where there was nothing.
    ///
    /// The next answer is only asked for once the keys of the last one are saved: a server
    /// may let go of what it gave out as soon as it is asked for more. So it can be
    /// stopped anywhere (the app closed, no network) and started from the front again.
    /// Ends with an error if the server's list has no end within the limits; the device
    /// is then to be left where it is.
    pub(super) async fn run(&mut self, mut tell: impl FnMut(Count)) -> Result<(), Stopped> {
        let before = self.count.events;
        loop {
            let mut request = get_events::msc3814::Request::new(self.device.clone());
            request.next_batch.clone_from(&self.cursor);
            let answer = rt::timeout(self.limits.request, self.client.send(request))
                .await
                .map_err(|_| Stopped::TooSlow)?
                .map_err(|err| Stopped::failed("could not ask what a stored device holds", &err))?;
            if answer.events.is_empty() {
                return Ok(());
            }
            self.count.events = self.count.events.saturating_add(answer.events.len());
            let batch = self.read(answer.events).await?;
            self.save(batch).await?;
            tell(self.count);
            if self.count.events.saturating_sub(before) >= self.limits.events {
                return Err(Stopped::Endless);
            }
            match answer.next_batch {
                // The last page. Our place stays before it: another look reads it once
                // more (a key that is here already costs nothing) with what came after.
                None => return Ok(()),
                // The same place again: a server that would keep us here for good.
                Some(next) if Some(&next) == self.cursor.as_ref() => return Err(Stopped::Endless),
                Some(next) => self.cursor = Some(next),
            }
            if self.since.elapsed() >= self.limits.whole {
                return Err(Stopped::Endless);
            }
        }
    }

    /// The message keys in `events`.
    ///
    /// One event at a time: the SDK keeps the last copy of a key it finds in what it is
    /// given, not the best, and one batch can hold two copies of one key.
    async fn read(&self, events: Vec<Raw<AnyToDeviceEvent>>) -> Result<Batch, Stopped> {
        // Whether the sender may be trusted is not asked here: the machine in memory knows
        // no devices. The SDK works it out when a message is read with the key.
        const SETTINGS: DecryptionSettings = DecryptionSettings {
            sender_device_trust_requirement: TrustRequirement::Untrusted,
        };
        let mut batch = Batch::new();
        let mut breath = Breath::new();
        for event in events {
            let infos = self
                .opened
                .receive_events(vec![event], &SETTINGS)
                .await
                .map_err(|err| Stopped::failed("could not read what a stored device held", &err))?;
            for info in infos {
                let session = self
                    .found
                    .get_inbound_group_session(&info.room_id, &info.session_id)
                    .await
                    .map_err(|err| Stopped::failed("a message key went missing", &err))?;
                let Some(session) = session else {
                    continue;
                };
                let place = (info.room_id, info.session_id);
                let best = match batch.get(&place) {
                    Some(before) => merged(before, &session).await?,
                    None => Some(session),
                };
                if let Some(best) = best {
                    batch.insert(place, best);
                }
            }
            breath.take().await;
        }
        Ok(batch)
    }

    /// Saves the keys of `batch` that are new to us or better than ours, and has the
    /// messages they are for decrypted.
    ///
    /// Between the comparison and the saving another copy can come in with the sync and
    /// be written over. The SDK's own import of keys has the same gap
    /// (`import_sessions_impl`); going answer by answer keeps it small.
    async fn save(&mut self, batch: Batch) -> Result<(), Stopped> {
        let mut changed = Vec::new();
        let mut breath = Breath::new();
        for ((room, session), new) in batch {
            let ours = self
                .ours
                .get_inbound_group_session(&room, &session)
                .await
                .map_err(|err| Stopped::failed("could not read our message keys", &err))?;
            let best = match ours {
                Some(ours) => merged(&ours, &new).await?,
                None => Some(new),
            };
            changed.extend(best);
            breath.take().await;
        }
        if changed.is_empty() {
            return Ok(());
        }
        let mut rooms: BTreeMap<OwnedRoomId, BTreeSet<String>> = BTreeMap::new();
        for session in &changed {
            rooms
                .entry(session.room_id().to_owned())
                .or_default()
                .insert(session.session_id().to_owned());
        }
        let saved = changed.len();
        // Not marked as backed up: the key backup takes them like any other new key.
        self.ours
            .save_inbound_group_sessions(changed, None)
            .await
            .map_err(|err| Stopped::failed("could not save message keys", &err))?;
        self.count.keys = self.count.keys.saturating_add(saved);
        // The SDK tells its listeners of keys that come with the sync, not of these.
        if let Some(cache) = self.client.event_cache() {
            for (room_id, sessions) in rooms {
                cache.request_decryption(DecryptionRetryRequest {
                    room_id,
                    utd_session_ids: sessions,
                    refresh_info_session_ids: BTreeSet::new(),
                });
            }
        }
        Ok(())
    }
}

/// What to keep of two copies of one message key: `None` if `ours` stays as it is.
///
/// These are the SDK's rules for a key that comes with the sync
/// (`Store::merge_received_group_session`, which it keeps to itself). A copy has two
/// sides. One is where it starts: the earlier, the more messages it opens. The other is
/// what is known of who it came from: whether the SDK shows its messages as sent by whom
/// they say depends on it. The better of each is kept, and a copy that does not fit ours
/// at all is not taken.
///
/// One rule is ours: a key that came straight from its sender is never given the record
/// of one that was passed on or imported, whatever is known of that one.
pub(super) async fn merged(
    ours: &InboundGroupSession,
    new: &InboundGroupSession,
) -> Result<Option<InboundGroupSession>, Stopped> {
    // The order in which the SDK ranks them, which its own comparison keeps to itself.
    let rank = |session: &InboundGroupSession| session.sender_data_type() as u8;
    let direct = |session: &InboundGroupSession| {
        !session.has_been_imported() && session.forwarder_data.is_none()
    };
    let kept_direct = direct(ours) && !direct(new);
    let better_known = rank(new) > rank(ours) && !kept_direct;
    let as_well_known = rank(new) >= rank(ours) && !kept_direct;
    Ok(match new.compare_ratchet(ours).await {
        SessionOrdering::Unconnected => None,
        SessionOrdering::Better if as_well_known => Some(new.clone()),
        SessionOrdering::Better => Some(starting_as(ours, new).await?),
        SessionOrdering::Equal => better_known.then(|| new.clone()),
        SessionOrdering::Worse if better_known => Some(starting_as(new, ours).await?),
        SessionOrdering::Worse => None,
    })
}

/// `session` with all that is known of it, starting where `other`, a copy of the same
/// key, starts. It is another key than the one that was backed up, if one was.
async fn starting_as(
    session: &InboundGroupSession,
    other: &InboundGroupSession,
) -> Result<InboundGroupSession, Stopped> {
    let mut pickle = session.pickle().await;
    pickle.pickle = other.pickle().await.pickle;
    pickle.backed_up = false;
    InboundGroupSession::from_pickle(pickle)
        .map_err(|err| Stopped::failed("could not put two copies of a message key together", &err))
}

/// Lets others have a turn now and then: a full device is minutes of work, and the
/// browser's page draws on the same thread.
struct Breath(Instant);

impl Breath {
    const TURN: Duration = Duration::from_millis(30);

    fn new() -> Self {
        Self(Instant::now())
    }

    async fn take(&mut self) {
        if self.0.elapsed() >= Self::TURN {
            #[cfg(target_family = "wasm")]
            rt::yield_turn().await;
            #[cfg(not(target_family = "wasm"))]
            tokio::task::yield_now().await;
            self.0 = Instant::now();
        }
    }
}
