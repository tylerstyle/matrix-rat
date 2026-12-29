//! The messages of a room for an agent: made as those of an archive, but each with how it and its
//! edit came, so that whoever reads them can judge whose word it is. If one cannot be read, it can
//! be told why. The browser app has no agents.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::{EncryptionInfo, TimelineEvent};
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk_base::crypto::types::events::CryptoContextInfo;

use super::Yielder;
use super::aggregate::{aggregate_events, unknown_device};
use super::items::{AggItem, AggKind};
use super::messages::{Profiles, convert_agg_item, load_profiles_into};
use crate::model::Message;
use crate::rt;

/// How long an agent's messages wait at most for what tells why one cannot be read.
#[cfg(not(target_family = "wasm"))]
const DEVICE_TIMEOUT: Duration = Duration::from_secs(10);

/// The room that [`vouched`] messages are in: it knows who their senders are and, if asked,
/// what the chat goes by, too, when it says why a message cannot be read: whether that is
/// older than this device, and what could still bring its key.
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) struct InRoom<'a> {
    room: &'a Room,
    /// Until when the server may be asked whether the account has a key backup. `None` where
    /// nobody is shown the reason, and once it was asked, whatever came of it.
    ask_until: Option<crate::time::Instant>,
    device: CryptoContextInfo,
}

#[cfg(not(target_family = "wasm"))]
impl<'a> InRoom<'a> {
    pub fn new(room: &'a Room) -> Self {
        Self {
            room,
            ask_until: None,
            device: unknown_device(),
        }
    }

    /// For messages whose reader is told why one of them cannot be read. The server is asked
    /// for that once, however many they are, and not waited for after `until`.
    pub fn saying_why(self, until: crate::time::Instant) -> Self {
        Self {
            ask_until: Some(until),
            ..self
        }
    }

    pub fn room(&self) -> &'a Room {
        self.room
    }

    /// What is known of this device, after asking if it has a part in what is said of `items`.
    async fn device(&mut self, items: &[AggItem]) -> CryptoContextInfo {
        let locked = |item: &AggItem| matches!(item.kind, AggKind::UnableToDecrypt(Some(_)));
        if items.iter().any(locked)
            && let Some(until) = self.ask_until.take()
        {
            let until = until.min(crate::time::Instant::now() + DEVICE_TIMEOUT);
            if let Ok(device) = rt::timeout_at(until, self.room.crypto_context_info()).await {
                self.device = device;
            }
        }
        self.device
    }
}

/// What a [`Vouched`] message holds.
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) enum Said {
    /// As it stands now: after an edit, what the edit says.
    Message(Box<MessageType>),
    Sticker,
    Poll,
    Redacted,
    Undecryptable,
    /// A kind of message that is not known here.
    Unknown,
}

/// A message as [`super::messages_from`] makes it, together with what it takes to judge whose
/// word it is. What it says and how that came are taken from the same event here, so
/// the one cannot be judged by the other's sender or key.
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) struct Vouched {
    pub message: Message,
    pub said: Said,
    /// How the message came: `None` for one in the clear.
    pub original: Option<Arc<EncryptionInfo>>,
    /// The same of the edit that says what it says now, if one does.
    pub edit: Option<Option<Arc<EncryptionInfo>>>,
}

/// [`super::messages_from`] for the agent channel: only what are messages (not who joined or
/// what was set), each with how it came. `raw`: oldest first.
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) async fn vouched(
    raw: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    room: Option<&mut InRoom<'_>>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Vec<Vouched> {
    let mut yielder = Yielder::new();
    let mut aggregated = aggregate_events(raw, rules, &mut yielder).await;
    let mut profiles = Profiles::default();
    if let Some(room) = room {
        load_profiles_into(room.room, &aggregated.items, &mut profiles, &mut yielder).await;
        aggregated.device = room.device(&aggregated.items).await;
    }
    let now = crate::time::Zone::Local.now();
    aggregated
        .items
        .iter()
        .filter_map(|item| {
            let said = match &item.kind {
                AggKind::Message { msgtype, .. } => Said::Message(Box::new(msgtype.clone())),
                AggKind::Sticker(_) => Said::Sticker,
                AggKind::Poll(_) => Said::Poll,
                AggKind::Redacted => Said::Redacted,
                AggKind::UnableToDecrypt(_) => Said::Undecryptable,
                AggKind::UnsupportedMessage => Said::Unknown,
                AggKind::MembershipChange { .. }
                | AggKind::ProfileChange
                | AggKind::OtherState { .. }
                | AggKind::Call
                | AggKind::UnreadableEvent => return None,
            };
            Some(Vouched {
                message: convert_agg_item(item, &aggregated, &profiles.known, own, ignored, &now)?,
                said,
                original: item.encryption_info.clone(),
                edit: item.edit_info.clone(),
            })
        })
        .collect()
}
