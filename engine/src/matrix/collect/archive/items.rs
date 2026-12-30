//! What is collected while the events of a room are put together: an [`AggItem`] for each event that
//! is shown, with its edits, reactions, votes and what is known of its thread. Everything is found
//! by its id: somebody can send thousands of edits or reactions for one message, and going through
//! a list for each of them would take forever.
//!
//! How the events come into it is in `aggregate.rs`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use matrix_sdk::deserialized_responses::{EncryptionInfo, UnableToDecryptInfo};
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContentWithoutRelation, UnstablePollStartContentBlock,
};
use matrix_sdk::ruma::events::room::message::{
    MessageType, RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::events::{AnySyncTimelineEvent, Mentions, StateEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedUserId, UserId};
use matrix_sdk_base::crypto::types::events::CryptoContextInfo;
use matrix_sdk_ui::timeline::MembershipChange;

use crate::matrix::convert::Because;

#[derive(Clone)]
pub(super) enum EditKind {
    RoomMessage(RoomMessageEventContentWithoutRelation),
    Poll(NewUnstablePollStartEventContentWithoutRelation),
}

#[derive(Clone)]
pub(super) struct StoredEdit {
    pub(super) event_id: OwnedEventId,
    pub(super) timestamp: MilliSecondsSinceUnixEpoch,
    pub(super) kind: EditKind,
    pub(super) raw: Raw<AnySyncTimelineEvent>,
    pub(super) encryption_info: Option<Arc<EncryptionInfo>>,
}

/// Already-validated standalone edits for a single target event, indexed both by
/// chronological sequence (for O(log N) winning-edit lookup) and by event ID (for
/// O(1)+O(log N) redaction without linear scans).
#[derive(Default)]
pub(super) struct ValidEdits {
    by_seq: BTreeMap<usize, StoredEdit>,
    seq_by_id: HashMap<OwnedEventId, usize>,
    #[cfg(test)]
    pub(super) lookup_steps: usize,
}

impl ValidEdits {
    pub(super) fn insert(&mut self, seq: usize, edit: StoredEdit) {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        let id = edit.event_id.clone();
        if let Some(old_seq) = self.seq_by_id.insert(id, seq) {
            self.by_seq.remove(&old_seq);
        }
        self.by_seq.insert(seq, edit);
    }

    pub(super) fn remove_by_id(&mut self, event_id: &OwnedEventId) -> bool {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        if let Some(seq) = self.seq_by_id.remove(event_id) {
            self.by_seq.remove(&seq);
            true
        } else {
            false
        }
    }

    pub(super) fn latest(&self) -> Option<&StoredEdit> {
        self.by_seq.last_key_value().map(|(_, edit)| edit)
    }
}

/// Per-target event-ID index (`HashMap` lookup/remove without linear `Vec::retain` scans).
#[derive(Clone)]
pub(super) struct TargetIndex<V> {
    map: HashMap<OwnedEventId, V>,
    #[cfg(test)]
    pub(super) lookup_steps: usize,
}

impl<V> Default for TargetIndex<V> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            #[cfg(test)]
            lookup_steps: 0,
        }
    }
}

impl<V> TargetIndex<V> {
    pub(super) fn insert(&mut self, id: OwnedEventId, value: V) -> Option<V> {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        self.map.insert(id, value)
    }

    pub(super) fn remove(&mut self, id: &OwnedEventId) -> Option<V> {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        self.map.remove(id)
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &V> {
        self.map.values()
    }

    pub(super) fn into_values(self) -> impl Iterator<Item = V> {
        self.map.into_values()
    }

    pub(super) fn extend_from(&mut self, other: Self) {
        #[cfg(test)]
        {
            self.lookup_steps += other.lookup_steps;
        }
        self.map.extend(other.map);
    }
}

#[derive(Clone)]
pub(super) struct StoredReaction {
    pub(super) seq: usize,
    pub(super) key: String,
    pub(super) sender: OwnedUserId,
}

#[derive(Clone, Copy)]
pub(super) enum AggRefKind {
    Edit,
    Reaction,
    PollResponse,
}

#[derive(Clone)]
pub(super) struct StoredPollResponse {
    pub(super) seq: usize,
    pub(super) sender: OwnedUserId,
    pub(super) timestamp: MilliSecondsSinceUnixEpoch,
    pub(super) answers: Vec<String>,
}

#[derive(Clone)]
pub(super) struct AggPoll {
    pub(super) poll_start: UnstablePollStartContentBlock,
    fallback_text: Option<String>,
    pub(super) responses: TargetIndex<StoredPollResponse>,
    pub(super) end_time: Option<MilliSecondsSinceUnixEpoch>,
    pub(super) has_been_edited: bool,
}

impl AggPoll {
    pub(super) fn new(
        poll_start: UnstablePollStartContentBlock,
        fallback_text: Option<String>,
    ) -> Self {
        Self {
            poll_start,
            fallback_text,
            responses: TargetIndex::default(),
            end_time: None,
            has_been_edited: false,
        }
    }

    pub(super) fn apply_edit(
        &mut self,
        replacement: NewUnstablePollStartEventContentWithoutRelation,
    ) -> bool {
        if self.end_time.is_some() {
            return false;
        }
        self.poll_start = replacement.poll_start;
        self.fallback_text = replacement.text;
        self.has_been_edited = true;
        true
    }
}

#[derive(Clone)]
pub(super) enum AggKind {
    Message {
        msgtype: MessageType,
        mentions: Option<Mentions>,
    },
    Sticker(Box<StickerEventContent>),
    Poll(Box<AggPoll>),
    Redacted,
    /// With what was found on trying; `None` for one that is not encrypted the way messages
    /// in rooms are.
    UnableToDecrypt(Option<Box<UnableToDecryptInfo>>),
    MembershipChange {
        user_id: OwnedUserId,
        display_name: Option<String>,
        change: Option<MembershipChange>,
        is_invite: bool,
    },
    ProfileChange,
    OtherState {
        what: StateEventType,
        /// See [`convert::leads_back`](crate::matrix::convert::leads_back).
        continues: bool,
    },
    Call,
    UnsupportedMessage,
    UnreadableEvent,
}

impl AggKind {
    /// What is left of a change of `user_id`'s membership or profile once it is deleted: that
    /// there was one.
    pub(super) fn deleted_change(user_id: OwnedUserId) -> Self {
        Self::MembershipChange {
            user_id,
            display_name: None,
            change: None,
            is_invite: false,
        }
    }
}

#[derive(Clone)]
pub(super) struct AggThreadSummary {
    pub(super) replies: u32,
    pub(super) latest_sender: Option<OwnedUserId>,
    pub(super) latest_body: Option<String>,
}

/// Active reactions on an item with O(1) lookup/insert/remove and exact
/// `IndexMap::swap_remove` key order matching `matrix-sdk-ui`'s `aggregations.rs`:
/// removing the last sender of an earlier key moves the last key into its slot.
#[derive(Default)]
pub(super) struct ReactionOrder {
    pub(super) entries: Vec<(String, HashSet<OwnedUserId>)>,
    index_by_key: HashMap<String, usize>,
    #[cfg(test)]
    pub(super) lookup_steps: usize,
}

impl ReactionOrder {
    fn add(&mut self, key: &str, sender: &OwnedUserId) {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        if let Some(&pos) = self.index_by_key.get(key) {
            self.entries[pos].1.insert(sender.clone());
        } else {
            let pos = self.entries.len();
            let mut senders = HashSet::with_capacity(1);
            senders.insert(sender.clone());
            self.entries.push((key.to_owned(), senders));
            self.index_by_key.insert(key.to_owned(), pos);
        }
    }

    fn remove(&mut self, key: &str, sender: &UserId) {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        let Some(&pos) = self.index_by_key.get(key) else {
            return;
        };
        let empty = {
            let senders = &mut self.entries[pos].1;
            senders.remove(sender);
            senders.is_empty()
        };
        if empty {
            self.entries.swap_remove(pos);
            self.index_by_key.remove(key);
            if let Some((moved_key, _)) = self.entries.get(pos) {
                self.index_by_key.insert(moved_key.clone(), pos);
            }
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.index_by_key.clear();
    }
}

pub(super) struct AggItem {
    pub(super) event_id: OwnedEventId,
    pub(super) sender: OwnedUserId,
    pub(super) timestamp: MilliSecondsSinceUnixEpoch,
    pub(super) raw: Raw<AnySyncTimelineEvent>,
    pub(super) encryption_info: Option<Arc<EncryptionInfo>>,
    pub(super) kind: AggKind,
    /// Original (unedited) kind kept so redacting an edit reverts cleanly.
    pub(super) unedited_kind: Option<Box<AggKind>>,
    pub(super) in_reply_to: Option<OwnedEventId>,
    pub(super) edited: bool,
    /// How the edit that `kind` is taken from came: `Some(None)` for one in the clear,
    /// `None` when the message is as it was sent.
    /// Only the agent channel asks for it (`vouched`).
    pub(super) edit_info: Option<Option<Arc<EncryptionInfo>>>,
    /// Active reactions in `IndexMap::swap_remove` key order with O(1) updates.
    pub(super) reactions: ReactionOrder,
    /// Who deleted this event and why (from `unsigned.redacted_because` or a live
    /// `m.room.redaction` event).
    pub(super) because: Because,
    /// Thread summary on a thread root, so namesake disambiguation learns the latest
    /// thread replier's ID as before.
    pub(super) thread_summary: Option<AggThreadSummary>,
}

impl AggItem {
    pub(super) fn new(
        event_id: OwnedEventId,
        sender: OwnedUserId,
        timestamp: MilliSecondsSinceUnixEpoch,
        raw: Raw<AnySyncTimelineEvent>,
        encryption_info: Option<Arc<EncryptionInfo>>,
        kind: AggKind,
    ) -> Self {
        Self {
            event_id,
            sender,
            timestamp,
            raw,
            encryption_info,
            kind,
            unedited_kind: None,
            in_reply_to: None,
            edited: false,
            edit_info: None,
            reactions: ReactionOrder::default(),
            because: Because::default(),
            thread_summary: None,
        }
    }

    /// What it says, if it is a message with words: what a reply to it quotes.
    pub(super) fn said(&self) -> Option<&MessageType> {
        if let AggKind::Message { msgtype, .. } = &self.kind {
            Some(msgtype)
        } else {
            None
        }
    }

    pub(super) fn is_msg_like(&self) -> bool {
        matches!(
            self.kind,
            AggKind::Message { .. }
                | AggKind::Sticker(_)
                | AggKind::Poll(_)
                | AggKind::Redacted
                | AggKind::UnableToDecrypt(_)
                | AggKind::UnsupportedMessage
        )
    }

    pub(super) fn record_thread_reply(&mut self, sender: OwnedUserId, body: Option<String>) {
        match &mut self.thread_summary {
            Some(summary) => {
                summary.replies = summary.replies.saturating_add(1);
                summary.latest_sender = Some(sender);
                summary.latest_body = body;
            }
            None => {
                self.thread_summary = Some(AggThreadSummary {
                    replies: 1,
                    latest_sender: Some(sender),
                    latest_body: body,
                });
            }
        }
    }

    pub(super) fn add_reaction(&mut self, key: &str, sender: &OwnedUserId) {
        if matches!(self.kind, AggKind::Redacted) {
            return;
        }
        self.reactions.add(key, sender);
    }

    pub(super) fn remove_reaction(&mut self, key: &str, sender: &UserId) {
        self.reactions.remove(key, sender);
    }

    pub(super) fn redact(&mut self, because: Because) {
        match &mut self.kind {
            AggKind::Message { .. }
            | AggKind::Sticker(_)
            | AggKind::Poll(_)
            | AggKind::UnableToDecrypt(_)
            | AggKind::Call
            | AggKind::UnsupportedMessage => {
                self.kind = AggKind::Redacted;
                self.unedited_kind = None;
                self.in_reply_to = None;
                self.edited = false;
                self.edit_info = None;
                self.reactions.clear();
                self.because = because;
            }
            AggKind::MembershipChange { user_id, .. } => {
                let user_id = user_id.clone();
                self.kind = AggKind::deleted_change(user_id);
            }
            // A profile is changed by whose it is.
            AggKind::ProfileChange => self.kind = AggKind::deleted_change(self.sender.clone()),
            AggKind::OtherState { continues, .. } => *continues = false,
            AggKind::Redacted => {
                if self.because.by.is_none() {
                    self.because = because;
                }
            }
            AggKind::UnreadableEvent => {}
        }
    }
}

pub(super) struct Aggregated {
    pub(super) items: Vec<AggItem>,
    pub(super) index_by_id: HashMap<OwnedEventId, usize>,
    /// What there is to know of this device to say why a message cannot be read. Unless an
    /// [`super::InRoom`] told it, a device about which nothing is known: then only what the event
    /// itself says counts.
    pub(super) device: CryptoContextInfo,
    /// Total per-target lookup/scan steps counted inside the indexed maps (`TargetIndex`,
    /// `ValidEdits`, `ReactionOrder`) during aggregation. Stays O(N) for indexed lookups and
    /// would explode to O(N^2) if any per-target `Vec::retain` / `Vec::position` scan returned.
    #[cfg(test)]
    pub(super) lookup_steps: usize,
}
