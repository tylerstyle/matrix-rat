//! Turning SDK timeline items into what the UI shows.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState};
use std::sync::Arc;

use jiff::ZonedDateTime;
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::room::create::RoomCreateEventContent;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::{
    AudioMessageEventContent, FormattedBody, LocationMessageEventContent, MessageType,
    VideoMessageEventContent,
};
use matrix_sdk::ruma::events::room::{ImageInfo as RumaImageInfo, MediaSource};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::events::{
    AnySyncTimelineEvent, Mentions, StateEventContentChange, StateEventType,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedUserId, UInt, UserId};
use matrix_sdk_base::crypto::types::events::UtdCause;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::{
    AnyOtherStateEventContentChange, EventSendState, EventTimelineItem, MembershipChange,
    MsgLikeKind, PollState, Profile, TimelineDetails, TimelineEventItemId, TimelineItem,
    TimelineItemContent, VirtualTimelineItem,
};

use crate::images::BlurHash;
use crate::model::{
    Attachment, AudioMeta, DeletedBy, Deletion, ImageInfo, ImageSource, ItemRef, MediaKind,
    MediaRef, Message, MsgKind, Reaction, SendState, Shield, UtdWhy, disambiguated,
};
use crate::text::{sanitize, sanitize_line};
use crate::time::Zone;

/// Maximum formatted HTML payload accepted from an incoming message event.
///
/// Larger payloads (or empty strings left after sanitization stops at its limit) fall
/// back to the message's plain `body`.
pub(super) const MAX_MESSAGE_HTML_BYTES: usize = 128 * 1024;

/// Longest type of a sound or a video that is kept, as its sender states it, in characters.
const MAX_STATED_TYPE: usize = 100;

fn bounded_html(formatted: Option<&FormattedBody>) -> Option<String> {
    bounded_html_with_limit(formatted, MAX_MESSAGE_HTML_BYTES)
}

fn bounded_html_with_limit(formatted: Option<&FormattedBody>, max_bytes: usize) -> Option<String> {
    let body = formatted?.body.as_str();
    (!body.is_empty() && body.len() <= max_bytes).then(|| body.to_owned())
}

/// The messages of `items`, every one made afresh: what [`Reuse::convert`] gives too,
/// which the worker uses. For tests and measurements.
#[cfg(test)]
pub fn convert(
    items: &Vector<Arc<TimelineItem>>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Vec<Message> {
    convert_at(items, own, ignored, &Zone::Local.now())
}

/// [`convert`] as it is at `now`.
#[cfg(test)]
pub(super) fn convert_at(
    items: &Vector<Arc<TimelineItem>>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
) -> Vec<Message> {
    let last = items.len().saturating_sub(1);
    // Room for every item, made once: collected from a `filter_map`, the list grew by
    // doubling, and the interface keeps this very list, with up to as many unused
    // messages again (784 bytes each) for every room it has shown.
    let mut messages = Vec::with_capacity(items.len());
    messages.extend(
        items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match item.as_event() {
                Some(event) => event_message(item.unique_id().0.clone(), event, own, ignored, now),
                None => read_marker(item, index == last),
            }),
    );
    messages
}

/// The line of a virtual item, if it has one: the read marker, kept even when every
/// item after it was hidden or ignored, so the UI knows no visible unread messages
/// follow it; but not as the very last item. Day separators are derived from the
/// messages' own dates.
fn read_marker(item: &TimelineItem, last: bool) -> Option<Message> {
    (matches!(item.as_virtual()?, VirtualTimelineItem::ReadMarker) && !last).then(|| Message {
        id: item.unique_id().0.clone(),
        kind: MsgKind::ReadMarker,
        ..Message::default()
    })
}

/// The messages of a timeline that changes: what was made of each event item is kept
/// and only what is new or changed is made again. A change of the open room is mostly
/// one item, and making every message afresh took 9 ms in a room of 5000.
///
/// What a message is made from:
///
/// - its item. The SDK never changes one: an edit, a reaction, a read receipt, a
///   decryption, a send state, the details of the message replied to, a sender's
///   profile or a thread's summary each put a new `Arc<TimelineItem>` in its place
///   (matrix-sdk-ui 0.21.0: `TimelineItem::with_kind`,
///   `ObservableItems::replace`), and nothing in an item changes behind a shared
///   reference. What was made is found by the address of the item and holds the item,
///   so that no other item can be put at that address while it is kept: the same
///   address is the same item, unchanged.
/// - whose account it is, whom the user ignores (hidden senders, reaction counts,
///   votes, quoted replies), and today's date and the local time's offset ("Today",
///   "Yesterday", the time). These are the same for every message; when one of them
///   changes, everything is made again.
/// - for a virtual item, whether it is the last one. Virtual items are not kept: a
///   read marker costs nothing to make.
///
/// What comes after (own name, read receipts, repeated events, threads) works on the
/// whole list and is done again on every change.
///
/// It keeps one message per event item there is (`None` for one not shown): as much
/// again as the list the interface is sent. Those of items that are gone are let go.
#[derive(Default)]
pub(super) struct Reuse {
    made: HashMap<usize, Made, BuildHasherDefault<Address>>,
    /// What everything in `made` was made with, besides its item.
    with: Option<With>,
    /// Counts the passes; an entry not seen in the last one is of an item that is gone.
    pass: u64,
    /// How many messages the last pass made and how many it used again.
    #[cfg(test)]
    pub(super) counts: (usize, usize),
}

/// What [`Reuse`] keeps for one item.
struct Made {
    /// Kept so that its address, the key, stays its own.
    item: Arc<TimelineItem>,
    /// `None` for an item that is not shown. Boxed: a hash table has room for more
    /// entries than it holds, and a message is large.
    message: Option<Box<Message>>,
    pass: u64,
}

/// What every message [`Reuse`] keeps was made with, besides its item.
struct With {
    own: OwnedUserId,
    ignored: HashSet<OwnedUserId>,
    day: jiff::civil::Date,
    /// Seconds east of UTC.
    offset: i32,
}

impl Reuse {
    /// Lets go of everything kept: the timeline was cleared or reset.
    pub(super) fn forget(&mut self) {
        self.made = HashMap::default();
    }

    /// The messages of `items`, as if every one was made afresh; made again only for
    /// the items that are new or changed since the last call.
    pub(super) fn convert(
        &mut self,
        items: &Vector<Arc<TimelineItem>>,
        own: &UserId,
        ignored: &HashSet<OwnedUserId>,
    ) -> Vec<Message> {
        self.convert_at(items, own, ignored, &Zone::Local.now())
    }

    /// [`Reuse::convert`] as it is at `now`.
    pub(super) fn convert_at(
        &mut self,
        items: &Vector<Arc<TimelineItem>>,
        own: &UserId,
        ignored: &HashSet<OwnedUserId>,
        now: &ZonedDateTime,
    ) -> Vec<Message> {
        let same = self.with.as_ref().is_some_and(|with| {
            *with.own == *own
                && with.ignored == *ignored
                && with.day == now.date()
                && with.offset == now.offset().seconds()
        });
        if !same {
            self.made.clear();
            self.with = Some(With {
                own: own.to_owned(),
                ignored: ignored.clone(),
                day: now.date(),
                offset: now.offset().seconds(),
            });
        }
        self.pass = self.pass.wrapping_add(1);
        let pass = self.pass;
        #[cfg(test)]
        {
            self.counts = (0, 0);
        }
        let last = items.len().saturating_sub(1);
        // Room for every item, made once: the interface keeps this very list.
        let mut messages = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let Some(event) = item.as_event() else {
                messages.extend(read_marker(item, index == last));
                continue;
            };
            let made = match self.made.entry(Arc::as_ptr(item) as usize) {
                Entry::Occupied(found) => {
                    #[cfg(test)]
                    {
                        self.counts.1 += 1;
                    }
                    found.into_mut()
                }
                Entry::Vacant(free) => {
                    #[cfg(test)]
                    {
                        self.counts.0 += 1;
                    }
                    let message =
                        event_message(item.unique_id().0.clone(), event, own, ignored, now);
                    free.insert(Made {
                        item: item.clone(),
                        message: message.map(Box::new),
                        pass,
                    })
                }
            };
            debug_assert!(Arc::ptr_eq(&made.item, item));
            made.pass = pass;
            if let Some(message) = &made.message {
                messages.push(Message::clone(message));
            }
        }
        self.made.retain(|_, made| made.pass == pass);
        messages
    }
}

/// Hashes the address of an item. Its low bits are the same for every item (they are
/// aligned), so it is spread over all bits.
#[derive(Default)]
struct Address(u64);

impl Hasher for Address {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x1000_0000_01b3);
        }
    }

    fn write_usize(&mut self, address: usize) {
        let spread = (address as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = spread ^ (spread >> 29);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Why a message could not be decrypted, from the cause the SDK worked out: `None` for one
/// that is not encrypted the way messages in rooms are.
pub(super) fn utd_why(cause: Option<UtdCause>) -> UtdWhy {
    let Some(cause) = cause else {
        return UtdWhy::Unsupported;
    };
    match cause {
        UtdCause::Unknown => UtdWhy::NoKey,
        UtdCause::SentBeforeWeJoined => UtdWhy::SentBeforeJoin,
        UtdCause::VerificationViolation => UtdWhy::SenderIdentityChanged,
        UtdCause::UnsignedDevice => UtdWhy::SenderDeviceUnsigned,
        UtdCause::UnknownDevice => UtdWhy::SenderDeviceUnknown,
        UtdCause::HistoricalMessageAndBackupIsDisabled => UtdWhy::HistoryNoBackup,
        UtdCause::HistoricalMessageAndDeviceIsUnverified => UtdWhy::HistoryNeedsVerification,
        UtdCause::WithheldForUnverifiedOrInsecureDevice => UtdWhy::WithheldUnverified,
        UtdCause::WithheldBySender => UtdWhy::Withheld,
        UtdCause::Malformed => UtdWhy::Malformed,
    }
}

/// Pass-through hasher for digests already computed with [`RandomState`].
#[derive(Default)]
struct Prehashed(u64);

impl Hasher for Prehashed {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.wrapping_mul(0x1000_0000_01b3) ^ u64::from(byte);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Whether a timeline of the SDK still holds events twice. The SDK has fixed every cause
/// we knew of; what takes repeated events out ([`EventDedup`], `collect::without_repeats`,
/// `agent::events_once`) is a net below it, and this is how the log says whether the net
/// still catches anything: one line for a timeline, with the number of copies alone.
#[derive(Default)]
pub(super) struct Repeats {
    said: bool,
}

impl Repeats {
    /// `net` took `copies` repeated events out of its timeline.
    pub(super) fn taken_out(&mut self, net: &'static str, copies: usize) {
        if copies > 0 && !self.said {
            self.said = true;
            tracing::debug!(net, copies, "the SDK's timeline held events twice");
        }
    }
}

/// Reusable scratch table for [`EventDedup::dedup`].
///
/// Kept per open timeline task so updates with no repeated events do a single linear
/// scan with zero heap allocations after warm-up.
#[derive(Default)]
pub(super) struct EventDedup {
    seen: HashSet<u64, BuildHasherDefault<Prehashed>>,
    hasher: RandomState,
    repeats: Repeats,
}

impl EventDedup {
    /// Removes duplicate event IDs from `messages` in place: each event is kept once,
    /// at its first copy's position (preserving that copy's stable `Message.id`), with
    /// the last copy's content (edits, reactions, redactions, decryptions, receipts).
    ///
    /// A safety net, for one pass over the messages. The causes known are fixed in the
    /// SDK we use: a live sync batch replayed on top of `event_cache.events()` while
    /// `TimelineBuilder::build()` runs, which left a block of events in the timeline twice
    /// while later updates targeted the trailing copy (in 0.20.0, matrix-rust-sdk PR #7284,
    /// and #7468 for updates sent out of order), and a timeline that fell behind its
    /// updates (`RecvError::Lagged`) and applied them twice (in 0.21.0, PR #7570).
    /// [`Repeats`] says in the log when there was something to take out.
    pub(super) fn dedup(&mut self, messages: &mut Vec<Message>) {
        if messages.len() < 2 {
            return;
        }
        self.seen.clear();
        self.seen.reserve(messages.len());
        let mut repeated = false;
        for message in messages.iter() {
            if let Some(id) = event_id(message)
                && !self.seen.insert(self.hasher.hash_one(id))
            {
                repeated = true;
                break;
            }
        }
        if !repeated {
            return;
        }
        let before = messages.len();
        dedup_with_latest(messages);
        self.repeats
            .taken_out("room", before.saturating_sub(messages.len()));
    }
}

fn event_id(message: &Message) -> Option<&str> {
    match message.item.as_ref()? {
        ItemRef::Event(id) => Some(id.as_str()),
        ItemRef::Transaction(_) => None,
    }
}

/// Exact deduplication pass run only when [`EventDedup::dedup`] spots a repeat (or a
/// hash collision). Keeps the first slot and its `Message.id`, takes the last copy's
/// content, leaves non-event items untouched, and keeps any `ReadMarker` right after
/// its preceding event's surviving copy.
fn dedup_with_latest(messages: &mut Vec<Message>) {
    let n = messages.len();
    let (dest, rm_relocate) = {
        let mut first: HashMap<&str, usize> = HashMap::with_capacity(n);
        let mut dest: Vec<usize> = Vec::with_capacity(n);
        let mut any_dup = false;
        let mut rm_pos = None;
        for (i, message) in messages.iter().enumerate() {
            if rm_pos.is_none() && message.kind == MsgKind::ReadMarker {
                rm_pos = Some(i);
            }
            if let Some(id) = event_id(message) {
                match first.entry(id) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(i);
                        dest.push(i);
                    }
                    std::collections::hash_map::Entry::Occupied(slot) => {
                        dest.push(*slot.get());
                        any_dup = true;
                    }
                }
            } else {
                dest.push(i);
            }
        }
        if !any_dup {
            // Spurious hash collision in the fast-path check; leave the list untouched.
            return;
        }
        // `ReadMarker` sits immediately after the last read event. If the SDK placed it
        // after a trailing duplicate (its `update_read_marker` searches from the back),
        // move it right after that event's surviving first copy.
        let rm_relocate = rm_pos.and_then(|rm| {
            let prev_event = messages[..rm]
                .iter()
                .rposition(|message| event_id(message).is_some())?;
            let anchor = dest[prev_event];
            (anchor < prev_event).then_some((rm, anchor))
        });
        (dest, rm_relocate)
    };

    // Move each later copy's content into its first copy's slot while keeping the first
    // copy's `id` so UI anchors (selection, scroll, edit/reply, playback) do not jump.
    for (i, &target) in dest.iter().enumerate() {
        if target < i {
            let (head, tail) = messages.split_at_mut(i);
            let first = &mut head[target];
            let later = &mut tail[0];
            // The SDK decrypts whichever copy it finds by position (keys imported from a
            // file, say), often the first: see `takes_over`.
            if !takes_over(
                first.kind == MsgKind::Undecryptable,
                later.kind == MsgKind::Undecryptable,
                true,
            ) {
                continue;
            }
            std::mem::swap(first, later);
            std::mem::swap(&mut first.id, &mut later.id);
        }
    }

    // Compact out superseded slots and track where the `ReadMarker` and its anchor land.
    let mut new_rm = None;
    let mut new_anchor = None;
    let mut write = 0;
    for (read, &target) in dest.iter().enumerate() {
        if target == read {
            if let Some((rm_pos, anchor)) = rm_relocate {
                if read == rm_pos {
                    new_rm = Some(write);
                }
                if read == anchor {
                    new_anchor = Some(write);
                }
            }
            if write != read {
                messages.swap(write, read);
            }
            write += 1;
        }
    }
    messages.truncate(write);

    if let (Some(rm_at), Some(anchor_at)) = (new_rm, new_anchor) {
        let insert_at = anchor_at + 1;
        if insert_at < rm_at {
            messages[insert_at..=rm_at].rotate_right(1);
        }
    }
}

/// Of two copies of one event that the SDK's timeline holds (see [`EventDedup`]),
/// whether `other` is the one to show in place of `shown`; `otherwise` says which it
/// would be were both locked or both readable. Decryption goes one way only, so a copy
/// still locked never stands in for one that was decrypted, and one decrypted always
/// does for one still locked.
pub(super) fn takes_over(shown_locked: bool, other_locked: bool, otherwise: bool) -> bool {
    if shown_locked == other_locked {
        otherwise
    } else {
        shown_locked
    }
}

/// Applies the room's current synced own display name to already-loaded own messages so
/// non-ambiguous display name changes do not wait for old SDK timeline items to refresh.
pub(super) fn apply_own_display_name(messages: &mut [Message], own_name: Option<&str>) {
    let Some(name) = own_name else {
        return;
    };
    if crate::text::is_blank(name) {
        return;
    }
    for msg in messages {
        if msg.own && !matches!(msg.kind, MsgKind::System | MsgKind::ReadMarker) {
            msg.sender = name.to_owned();
        }
    }
}

/// One line saying what a message is, for the room list.
pub(super) fn preview(content: &TimelineItemContent) -> String {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk_ui TimelineItemContent, MsgLikeKind, and ruma MessageType"
    )]
    let text = match content {
        TimelineItemContent::MsgLike(content) => match &content.kind {
            MsgLikeKind::Message(message) => match message.msgtype() {
                MessageType::Image(_) => "sent a picture".to_owned(),
                MessageType::Video(_) => "sent a video".to_owned(),
                MessageType::Audio(audio) => {
                    if audio.voice.is_some() {
                        "sent a voice message".to_owned()
                    } else {
                        "sent an audio message".to_owned()
                    }
                }
                MessageType::Location(loc) => format!("📍 {}", location_label(loc)),
                MessageType::File(file) => format!("📎 {}", file.filename()),
                other => super::asked::body(other),
            },
            MsgLikeKind::Sticker(_) => "sent a sticker".to_owned(),
            MsgLikeKind::Poll(poll) => {
                let q = sanitize_line(&poll.results().question);
                let q = q.trim();
                if q.is_empty() {
                    "started a poll".to_owned()
                } else {
                    format!("📊 {q}")
                }
            }
            MsgLikeKind::Redacted => "deleted a message".to_owned(),
            MsgLikeKind::UnableToDecrypt(_) => "encrypted message".to_owned(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    // The first line with something on it, without a quoted reply above it.
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('>'))
        .unwrap_or_default();
    crate::text::truncate(&sanitize_line(line), 160)
}

/// The name of `user`: their display name, or the first part of their ID where they
/// have none (which the SDK counts as their name too, when it looks for others of the
/// same name).
pub(super) fn display_name(profile: &TimelineDetails<Profile>, user: &UserId) -> String {
    if let TimelineDetails::Ready(Profile {
        display_name: Some(name),
        ..
    }) = profile
        && !crate::text::is_blank(&sanitize_line(name))
    {
        sanitize_line(name)
    } else {
        user.localpart().to_owned()
    }
}

/// Whether someone else in the room goes by the same name, as far as the SDK knows (in
/// a room whose members are not all loaded yet it may not know).
pub(super) fn ambiguous(profile: &TimelineDetails<Profile>) -> bool {
    matches!(
        profile,
        TimelineDetails::Ready(Profile {
            display_name_ambiguous: true,
            ..
        })
    )
}

/// The name of `user` as shown: with their ID after it where someone else in the room
/// goes by the same name.
pub(super) fn shown_name(profile: &TimelineDetails<Profile>, user: &UserId) -> String {
    let name = display_name(profile, user);
    if ambiguous(profile) {
        disambiguated(&name, user.as_str())
    } else {
        name
    }
}

pub(super) fn local_time(timestamp: MilliSecondsSinceUnixEpoch) -> Option<ZonedDateTime> {
    Zone::Local.at_millis(u64::from(timestamp.get()))
}

/// "Today", "Yesterday", or a date.
pub fn day_label(when: &ZonedDateTime, now: &ZonedDateTime) -> String {
    crate::dates::day_line(when.date(), now.date())
}

/// The text of a message, a change or a deletion that could not be sent: `reason`, and when the
/// failure may pass, that it is tried again by itself (`outbox` does that).
fn send_error(reason: String, recoverable: bool) -> String {
    match (recoverable, reason.is_empty()) {
        (true, true) => "trying again".to_owned(),
        (true, false) => format!("{reason} · trying again"),
        (false, _) => reason,
    }
}

/// `None` for events that are not worth a line in a chat view.
pub(super) fn event_message(
    id: String,
    event: &EventTimelineItem,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
) -> Option<Message> {
    if !event.is_own() && ignored.contains(event.sender()) {
        return None;
    }
    let mut message = Message {
        shield: shield(event),
        id,
        item: Some(match event.identifier() {
            TimelineEventItemId::EventId(id) => ItemRef::Event(id.to_string()),
            TimelineEventItemId::TransactionId(id) => ItemRef::Transaction(id.to_string()),
        }),
        state: match event.send_state() {
            Some(EventSendState::NotSentYet { .. }) => SendState::Sending,
            Some(EventSendState::SendingFailed { .. }) => SendState::Failed,
            _ => SendState::Sent,
        },
        encrypted: event.encryption_info().is_some() || event.content().is_unable_to_decrypt(),
        ..begun(
            event.sender(),
            event.sender_profile(),
            event.timestamp(),
            event.is_own(),
            now,
        )
    };
    match event.send_state() {
        // The browser learns nothing of an upload's progress (`Uploads::new`): all the
        // SDK says there is that a part is done, as 100%, while the file itself still goes.
        Some(EventSendState::NotSentYet {
            progress: Some(upload),
        }) if cfg!(not(target_family = "wasm")) => {
            let progress = upload.progress;
            message.upload = Some((progress.current as u64, progress.total as u64));
        }
        Some(EventSendState::SendingFailed {
            error,
            is_recoverable,
        }) => {
            message.send_error = Some(send_error(
                super::upload::failure_reason(error),
                *is_recoverable,
            ));
            message.send_lost = super::upload::file_gone(error);
        }
        _ => {}
    }
    // Our changes to it that could not be sent: they wait for Enter or Del, and hold up
    // what we send after them in the room (see `prepare_messages`).
    if let Some(EventSendState::SendingFailed {
        error,
        is_recoverable,
    }) = event.edit_send_state()
    {
        message.edit_error = Some(send_error(
            super::upload::failure_reason(error),
            *is_recoverable,
        ));
    }
    if let Some(EventSendState::SendingFailed {
        error,
        is_recoverable,
    }) = event.redaction_send_state()
    {
        message.delete_error = Some(send_error(
            super::upload::failure_reason(error),
            *is_recoverable,
        ));
    }
    // (Whether they wait for something else, or are gone in a moment, is not known here.)
    let on_its_way = |state| matches!(state, Some(&EventSendState::NotSentYet { .. }));
    message.waits.edit = on_its_way(event.edit_send_state());
    message.waits.deletion = on_its_way(event.redaction_send_state());

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk_ui TimelineItemContent, TimelineDetails and MsgLikeKind"
    )]
    let says = match event.content() {
        TimelineItemContent::MsgLike(content) => {
            message.thread = super::threads::summary(content, ignored);
            // Any event can carry reactions; they are shown under messages only, and those
            // on other events are left out.
            message.reactions = event
                .reactions()
                .iter()
                .filter_map(|(key, senders)| {
                    let mut reaction = reaction(key, senders.keys(), own, ignored)?;
                    let ours = senders.get(own).and_then(|info| info.send_state.as_ref());
                    message.waits.reaction |= on_its_way(ours);
                    if let Some(EventSendState::SendingFailed {
                        error,
                        is_recoverable,
                    }) = ours
                    {
                        reaction.failed = true;
                        message.reaction_error.get_or_insert_with(|| {
                            send_error(super::upload::failure_reason(error), *is_recoverable)
                        });
                    }
                    Some(reaction)
                })
                .collect();
            if let Some(reply) = &content.in_reply_to {
                let original = match &reply.event {
                    TimelineDetails::Ready(original) => Some((
                        &*original.sender,
                        &original.sender_profile,
                        original.content.as_message().map(|said| said.msgtype()),
                    )),
                    _ => None,
                };
                answers(&mut message, &reply.event_id, original, ignored);
            }
            match &content.kind {
                MsgLikeKind::Message(said) => Says::Message {
                    content: said.msgtype(),
                    mentions: said.mentions(),
                    edited: said.is_edited(),
                    sent: event.original_json(),
                },
                MsgLikeKind::Redacted => Says::Deleted {
                    by: deleter(event, own),
                    reason: event.redaction_reason(),
                },
                MsgLikeKind::UnableToDecrypt(encrypted) => {
                    Says::Locked(utd_why(encrypted.utd_cause()))
                }
                MsgLikeKind::Sticker(sticker) => Says::Sticker(sticker.content()),
                MsgLikeKind::Poll(poll) => Says::Poll(Poll::of(poll, event.is_editable())),
                _ => Says::Unsupported,
            }
        }
        TimelineItemContent::MembershipChange(change) => Says::Membership {
            user: change.user_id(),
            name: change.display_name(),
            change: change.change(),
            invites: matches!(
                change.content(),
                StateEventContentChange::Original { content, .. }
                    if content.membership == MembershipState::Invite
            ),
        },
        TimelineItemContent::ProfileChange(_) => Says::Profile,
        TimelineItemContent::OtherState(state) => Says::State {
            what: state.content().event_type(),
            continues: continues_older(state.content()),
        },
        TimelineItemContent::CallInvite | TimelineItemContent::RtcNotification { .. } => Says::Call,
        _ => Says::Unreadable,
    };
    say(
        message,
        says,
        event.sender(),
        event.sender_profile(),
        own,
        ignored,
    )
}

/// What an event says, as far as a message shows it. The chat has it from an item of the
/// SDK's timeline ([`event_message`]); the archive, the gallery and an agent's older
/// messages have it from the event alone, without a timeline (`collect::archive`).
///
/// What only an open chat knows is not in here: whether and how a message of ours was sent
/// and a doubt about the sender (judged by keys as they are now), which [`event_message`]
/// puts into the message, and what became of a request to verify, which the open room adds
/// once it is known (`asked::Requests`).
pub(super) enum Says<'a> {
    Message {
        /// After an edit, what the edit says; so are the `mentions`.
        content: &'a MessageType,
        mentions: Option<&'a Mentions>,
        edited: bool,
        /// Its event as it was first sent (see [`attach_video`]).
        sent: Option<&'a Raw<AnySyncTimelineEvent>>,
    },
    Sticker(&'a StickerEventContent),
    Poll(Poll),
    Deleted {
        by: Deleter,
        reason: Option<&'a str>,
    },
    /// It cannot be decrypted.
    Locked(UtdWhy),
    /// A message of a kind that is not known here.
    Unsupported,
    Membership {
        user: &'a UserId,
        /// What the change calls them.
        name: Option<String>,
        change: Option<MembershipChange>,
        /// Whether they are invited after it.
        invites: bool,
    },
    Profile,
    State {
        what: StateEventType,
        /// Whether it is the creation of a room that continues an older one ([`leads_back`]).
        continues: bool,
    },
    Call,
    /// An event that makes no sense here.
    Unreadable,
}

/// A message of `sender` that does not say anything yet: whose it is and when it was sent.
pub(super) fn begun(
    sender: &UserId,
    profile: &TimelineDetails<Profile>,
    at: MilliSecondsSinceUnixEpoch,
    own: bool,
    now: &ZonedDateTime,
) -> Message {
    let when = local_time(at);
    Message {
        time: when
            .as_ref()
            .map(|t| t.strftime("%H:%M").to_string())
            .unwrap_or_default(),
        day: when.as_ref().map(|t| day_label(t, now)).unwrap_or_default(),
        date: when.map(|t| t.date()),
        sent_at: Some(u64::from(at.get())),
        own,
        sender: display_name(profile, sender),
        sender_id: Some(sender.to_string()),
        sender_ambiguous: ambiguous(profile),
        ..Message::default()
    }
}

/// The reaction `key` as it is counted under a message, from those who chose it; `None` if
/// all of them are `ignored`.
pub(super) fn reaction<'a>(
    key: &str,
    senders: impl IntoIterator<Item = &'a OwnedUserId>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Option<Reaction> {
    let mut count = 0u32;
    let mut ours = false;
    for sender in senders {
        ours |= sender == own;
        count += u32::from(!ignored.contains(sender));
    }
    (count > 0).then(|| Reaction {
        key: key.to_owned(),
        count,
        own: ours,
        failed: false,
    })
}

/// Makes `message` an answer to the event `id`. `original`: that event where it is at hand,
/// as its sender, their profile, and what it says if it is a message with words.
pub(super) fn answers(
    message: &mut Message,
    id: &EventId,
    original: Option<(&UserId, &TimelineDetails<Profile>, Option<&MessageType>)>,
    ignored: &HashSet<OwnedUserId>,
) {
    message.reply_event = Some(id.to_string());
    message.reply_to = Some(match original {
        Some((sender, ..)) if ignored.contains(sender) => {
            (String::new(), "message from ignored user".to_owned())
        }
        Some((sender, profile, said)) => {
            message.reply_sender = Some(sender.to_string());
            (
                shown_name(profile, sender),
                said.map_or_else(|| "a message".to_owned(), super::asked::body),
            )
        }
        None => (String::new(), "an earlier message".to_owned()),
    });
}

/// Puts what an event of `sender` `says` into `message`, and makes the text of other people
/// in it safe to show. `None` for an event that is not worth a line in a chat view.
pub(super) fn say(
    mut message: Message,
    says: Says<'_>,
    sender: &UserId,
    profile: &TimelineDetails<Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Option<Message> {
    // In a line of its own ("… joined") the name stands alone: told apart there.
    let shown = || shown_name(profile, sender);
    // Whom such a line is about, unless it says somebody else.
    let subject = |message: &Message| Some((message.sender.clone(), sender.to_string()));
    match says {
        Says::Message {
            content,
            mentions,
            edited,
            sent,
        } => {
            message.edited = edited;
            message.mentions = mentions.cloned();
            message.body = message_text(&mut message, content, sent);
        }
        Says::Sticker(content) => {
            let (image, body) = sticker_parts(content);
            message.body = body;
            message.image = Some(image);
        }
        Says::Poll(poll) => convert_poll(&mut message, poll, own, ignored),
        Says::Deleted { by, reason } => {
            // A deleted message has no content to doubt.
            message.shield = None;
            message.kind = MsgKind::Redacted;
            message.body = "Message deleted".to_owned();
            message.deleted = Some(Deletion {
                reason: deletion_reason(reason),
                by: match by {
                    Deleter::Sender => DeletedBy::Sender,
                    Deleter::Us => DeletedBy::Us,
                    // Named by `receipts::Names`, as readers are.
                    Deleter::Other(user) => DeletedBy::Other {
                        user_id: user.to_string(),
                        name: sanitize_line(user.as_str()),
                    },
                },
            });
        }
        Says::Locked(why) => {
            message.kind = MsgKind::Undecryptable;
            message.body = why.text().to_owned();
            message.utd = Some(why);
        }
        Says::Unsupported => message.body = "[unsupported message]".to_owned(),
        Says::Membership {
            user,
            name,
            change,
            invites,
        } => {
            // Whom it is about, told apart from a namesake: one's own joining or
            // leaving as the sender is; someone else by the name the change gives
            // them (with their ID where a namesake is loaded: see `mark_namesakes`).
            let shown = shown();
            let (name, who) = if user == sender {
                (message.sender.clone(), shown.clone())
            } else {
                let name = name
                    .map(|name| sanitize_line(&name))
                    .filter(|name| !crate::text::is_blank(name))
                    .unwrap_or_else(|| sanitize_line(user.localpart()));
                (name.clone(), name)
            };
            message.subject = Some((name, user.to_string()));
            let what = membership_change_text(change, invites, &shown);
            system(&mut message, format!("{who} {what}"));
        }
        Says::Profile => {
            message.subject = subject(&message);
            system(&mut message, format!("{} updated their profile", shown()));
        }
        Says::State { what, continues } => {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "foreign ruma StateEventType"
            )]
            let did = match what {
                StateEventType::RoomName => "changed the room name",
                StateEventType::RoomTopic => "changed the topic",
                StateEventType::RoomAvatar => "changed the room picture",
                StateEventType::RoomEncryption => "changed encryption (now on)",
                StateEventType::RoomCreate if continues => {
                    message.continues = true;
                    "created this room to continue an older one"
                }
                StateEventType::RoomCreate => "created the room",
                // Power levels, join rules and the like: noise in a chat view.
                _ => return None,
            };
            message.subject = subject(&message);
            system(&mut message, format!("{} {did}", shown()));
        }
        Says::Call => {
            message.subject = subject(&message);
            system(&mut message, format!("{} started a call", shown()));
        }
        Says::Unreadable => system(&mut message, "An event this app cannot read".to_owned()),
    }
    // Text from other people goes to the terminal: no control characters.
    message.sender = sanitize_line(&message.sender);
    message.body = sanitize(&message.body);
    if let Some((sender, quoted)) = &mut message.reply_to {
        *sender = sanitize_line(sender);
        *quoted = sanitize_line(quoted);
    }
    for reaction in &mut message.reactions {
        reaction.key = sanitize_line(&reaction.key);
    }
    Some(message)
}

/// Puts what a message with `content` is and carries into `message`; its text. `sent`: see
/// [`attach_video`].
fn message_text(
    message: &mut Message,
    content: &MessageType,
    sent: Option<&Raw<AnySyncTimelineEvent>>,
) -> String {
    match content {
        MessageType::Emote(c) => {
            message.kind = MsgKind::Emote;
            message.html = bounded_html(c.formatted.as_ref());
            c.body.clone()
        }
        MessageType::Text(c) => {
            message.html = bounded_html(c.formatted.as_ref());
            c.body.clone()
        }
        MessageType::Notice(c) => {
            message.kind = MsgKind::Notice;
            message.html = bounded_html(c.formatted.as_ref());
            c.body.clone()
        }
        MessageType::ServerNotice(c) => {
            message.kind = MsgKind::Notice;
            c.body.clone()
        }
        MessageType::Image(c) => {
            let image = image_info(
                c.source.clone(),
                c.filename(),
                c.caption(),
                c.info.as_deref(),
            );
            let text = image_fallback(&image);
            message.image = Some(image);
            text
        }
        MessageType::File(c) => {
            let size = c.info.as_ref().and_then(|info| info.size);
            attach_media(
                message,
                MediaKind::File,
                "📎",
                &c.source,
                c.filename(),
                c.caption(),
                size,
                None,
                None,
            )
        }
        MessageType::Video(c) => attach_video(message, c, sent),
        MessageType::Audio(c) => {
            let (kind, icon) = if c.voice.is_some() {
                (MediaKind::Voice, "🎤")
            } else {
                (MediaKind::Audio, "🔊")
            };
            let meta = audio_meta(c);
            // The bounded length: a sender's absurd one is not shown.
            let duration = meta.duration;
            let waveform = waveform_bars(&meta.waveform);
            let size = c.info.as_ref().and_then(|info| info.size);
            let summary = attach_media(
                message,
                kind,
                icon,
                &c.source,
                c.filename(),
                c.caption(),
                size,
                duration,
                waveform.as_deref(),
            );
            if let Some(file) = &mut message.file {
                file.audio = Some(Arc::new(meta));
            }
            summary
        }
        MessageType::Location(c) => format_location(c),
        MessageType::VerificationRequest(_) => {
            message.kind = MsgKind::Notice;
            super::asked::ASKED.to_owned()
        }
        other => other.body().to_owned(),
    }
}

/// Text after the subject for a room membership change event. When `change` is `None`
/// (same previous and new membership) and the new state is `invite`, render it as a
/// repeated invitation instead of a generic membership change.
fn membership_change_text(
    change: Option<MembershipChange>,
    is_invite: bool,
    shown: &str,
) -> String {
    match change {
        Some(MembershipChange::Joined | MembershipChange::InvitationAccepted) => {
            "joined".to_owned()
        }
        Some(MembershipChange::Left) => "left".to_owned(),
        Some(MembershipChange::Invited) => format!("was invited by {shown}"),
        Some(MembershipChange::None) if is_invite => format!("was invited again by {shown}"),
        Some(MembershipChange::InvitationRejected) => "declined the invitation".to_owned(),
        Some(MembershipChange::InvitationRevoked) => "had their invitation withdrawn".to_owned(),
        Some(MembershipChange::Kicked) => format!("was removed by {shown}"),
        Some(MembershipChange::Banned | MembershipChange::KickedAndBanned) => {
            format!("was banned by {shown}")
        }
        Some(MembershipChange::Unbanned) => format!("was unbanned by {shown}"),
        Some(MembershipChange::Knocked) => "asked to join".to_owned(),
        _ => "changed membership".to_owned(),
    }
}

/// Who deleted a deleted event (see [`deleter`]).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Deleter {
    /// Its sender, or someone not known.
    Sender,
    /// We did, someone else's event.
    Us,
    /// Someone else did.
    Other(OwnedUserId),
}

impl Deleter {
    /// Who `by` is for an event of `sender`, as `own` sees it.
    pub(super) fn of(by: Option<&UserId>, sender: &UserId, own: &UserId) -> Self {
        match by {
            Some(user) if user == sender => Self::Sender,
            Some(user) if user == own => Self::Us,
            Some(user) => Self::Other(user.to_owned()),
            None => Self::Sender,
        }
    }
}

/// Who deleted `event`, which is deleted. While a deletion of ours is on its way, it
/// is ours. Otherwise the server's copy says ([`redacted_because`]; the SDK keeps only the
/// reason, see `redaction_reason`). Where it does not say (some servers; a deletion that has
/// just come in, before the event cache's copy), it counts as the sender's.
pub(super) fn deleter(event: &EventTimelineItem, own: &UserId) -> Deleter {
    if event.redaction_send_state().is_some() {
        return if event.sender() == own {
            Deleter::Sender
        } else {
            Deleter::Us
        };
    }
    let said = event.original_json().map(redacted_because);
    let by = said.as_ref().and_then(|said| said.by.as_deref());
    Deleter::of(by, event.sender(), own)
}

/// What a deletion says: who deleted the event, and why. No `Debug`: neither is for a log.
#[derive(Clone, Default)]
pub(super) struct Because {
    pub(super) by: Option<OwnedUserId>,
    /// As it was written (see [`deletion_reason`]).
    pub(super) reason: Option<String>,
}

/// What the deletion of `event` says, which a deleted event carries in
/// `unsigned.redacted_because`; nothing where it does not.
pub(super) fn redacted_because(event: &Raw<AnySyncTimelineEvent>) -> Because {
    #[derive(serde::Deserialize)]
    struct Unsigned {
        redacted_because: Option<Redaction>,
    }
    #[derive(serde::Deserialize)]
    struct Redaction {
        sender: Option<OwnedUserId>,
        // Anything: a strange one takes nothing from who it was.
        content: Option<serde_json::Value>,
    }
    let redaction = event
        .get_field::<Unsigned>("unsigned")
        .ok()
        .flatten()
        .and_then(|unsigned| unsigned.redacted_because);
    let Some(redaction) = redaction else {
        return Because::default();
    };
    Because {
        by: redaction.sender,
        reason: redaction
            .content
            .as_ref()
            .and_then(|content| content.get("reason")?.as_str())
            .map(str::to_owned),
    }
}

/// The reason given for a deletion, made safe for one line: no control characters, no
/// direction overrides, one space where there were several, at most
/// [`Deletion::REASON_MAX`] columns. `None` for one that shows nothing.
fn deletion_reason(reason: Option<&str>) -> Option<String> {
    let line = sanitize_line(reason?);
    let line = line
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if crate::text::is_blank(&line) {
        return None;
    }
    Some(crate::text::truncate(&line, Deletion::REASON_MAX))
}

/// What the SDK advises to warn about, in its lenient mode: people who have never been
/// verified are not marked (most contacts never are), only what contradicts an
/// expectation. "Authenticity not guaranteed" covers harmless history restored from
/// the backup as well as a device that could not be tied to its owner; the SDK does
/// not tell them apart, so it is shown, as a quiet remark rather than a warning.
fn shield(event: &EventTimelineItem) -> Option<Shield> {
    use matrix_sdk_ui::timeline::TimelineEventShieldState as State;
    use matrix_sdk_ui::timeline::TimelineEventShieldStateCode as Code;
    let (State::Red { code } | State::Grey { code }) = event.get_shield(false) else {
        return None;
    };
    match code {
        Code::UnknownDevice | Code::UnsignedDevice => Some(Shield::UnverifiedDevice),
        Code::VerificationViolation => Some(Shield::IdentityChanged),
        Code::MismatchedSender => Some(Shield::SenderMismatch),
        Code::SentInClear => Some(Shield::NotEncrypted),
        Code::AuthenticityNotGuaranteed => Some(Shield::Unconfirmed),
        // Never produced in lenient mode.
        Code::UnverifiedIdentity => None,
    }
}

fn media_source_key(source: &MediaSource) -> String {
    match source {
        MediaSource::Plain(uri) => uri.to_string(),
        MediaSource::Encrypted(file) => file.url.to_string(),
    }
}

fn parse_dimensions(width: Option<UInt>, height: Option<UInt>) -> Option<(u32, u32)> {
    let width = u32::try_from(u64::from(width?)).ok()?;
    let height = u32::try_from(u64::from(height?)).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

fn format_duration(duration: std::time::Duration) -> String {
    crate::audio::length(duration)
}

/// The line of bars under a voice message; `None` without a waveform.
fn waveform_bars(waveform: &[u16]) -> Option<String> {
    (!waveform.is_empty()).then(|| crate::audio::bars(waveform))
}

/// What a voice or audio message says about its sound, bounded: a believable length,
/// a short waveform, and its type (only ever used to pick a file ending).
pub(super) fn audio_meta(content: &AudioMessageEventContent) -> AudioMeta {
    let stated = content
        .info
        .as_ref()
        .and_then(|info| info.duration)
        .or_else(|| content.audio.as_ref().map(|audio| audio.duration));
    // As many as the event holds, which is bounded by the size of an event.
    let amplitudes: Vec<u64> = content
        .audio
        .as_ref()
        .map(|audio| {
            audio
                .waveform
                .iter()
                .map(|sample| u64::from(sample.get()))
                .collect()
        })
        .unwrap_or_default();
    AudioMeta {
        duration: stated.and_then(crate::audio::bounded_duration),
        waveform: crate::audio::bounded_waveform(&amplitudes),
        mime: content
            .info
            .as_ref()
            .and_then(|info| info.mimetype.as_deref())
            .map(|mime| sanitize_line(mime).chars().take(MAX_STATED_TYPE).collect()),
    }
}

pub(super) fn location_label(c: &LocationMessageEventContent) -> String {
    let uri = sanitize_line(c.geo_uri());
    let desc = c
        .location
        .as_ref()
        .and_then(|loc| loc.description.as_deref())
        .map(sanitize_line)
        .filter(|d| !d.trim().is_empty())
        .or_else(|| {
            let plain = sanitize_line(c.plain_text_representation());
            (!plain.trim().is_empty() && plain != uri).then_some(plain)
        });
    if let Some(desc) = desc {
        return desc;
    }
    if crate::rich::safe_geo_uri(&uri) {
        return uri;
    }
    "Location".to_owned()
}

pub(super) fn format_location(c: &LocationMessageEventContent) -> String {
    let uri = sanitize_line(c.geo_uri());
    let safe_uri = crate::rich::safe_geo_uri(&uri);
    let desc = c
        .location
        .as_ref()
        .and_then(|loc| loc.description.as_deref())
        .map(sanitize_line)
        .filter(|d| !d.trim().is_empty())
        .or_else(|| {
            let plain = sanitize_line(c.plain_text_representation());
            (!plain.trim().is_empty() && plain != uri).then_some(plain)
        });
    match (desc, safe_uri) {
        (Some(desc), true) if desc.contains(&uri) => format!("📍 {desc}"),
        (Some(desc), true) => format!("📍 {desc} · {uri}"),
        (Some(desc), false) => format!("📍 {desc}"),
        (None, true) => format!("📍 {uri}"),
        (None, false) => "📍 Location".to_owned(),
    }
}

/// Marks a message as carrying a file or playable media and returns the summary text.
#[allow(clippy::too_many_arguments)]
fn attach_media(
    message: &mut Message,
    kind: MediaKind,
    icon: &str,
    source: &MediaSource,
    filename: &str,
    caption: Option<&str>,
    size: Option<UInt>,
    duration: Option<std::time::Duration>,
    waveform: Option<&str>,
) -> String {
    let key = media_source_key(source);
    let name = sanitize_line(filename);
    let name = if name.trim().is_empty() {
        match kind {
            MediaKind::Voice => "voice message",
            MediaKind::Audio => "audio",
            MediaKind::Video => "video",
            MediaKind::File | MediaKind::Picture => "attachment",
        }
        .to_owned()
    } else {
        name
    };
    let size = size.map(u64::from);
    let mut text = format!("{icon} {name}");
    if let Some(duration) = duration {
        text.push_str(" · ");
        text.push_str(&format_duration(duration));
    }
    if let Some(size) = size {
        text.push_str(" · ");
        text.push_str(&crate::images::human_size(size));
    }
    if let Some(bars) = waveform {
        text.push('\n');
        text.push_str(bars);
    }
    if let Some(caption) = caption.map(sanitize).filter(|c| !c.trim().is_empty()) {
        text.push('\n');
        text.push_str(&caption);
    }
    message.file = Some(Attachment {
        key: sanitize_line(&key),
        name,
        size,
        kind,
        source: Box::new(source.clone()),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    text
}

#[derive(serde::Deserialize)]
struct MauGifInfo {
    #[serde(rename = "fi.mau.gif")]
    gif: Option<bool>,
}

#[derive(serde::Deserialize)]
struct MauGifContent {
    #[serde(rename = "fi.mau.gif")]
    gif: Option<bool>,
    info: Option<MauGifInfo>,
}

/// Whether an `m.video` event marks itself as a bridged silent looping GIF
/// via `content.info["fi.mau.gif"] == true` or `content["fi.mau.gif"] == true`.
fn is_mau_gif(event: &Raw<AnySyncTimelineEvent>) -> bool {
    event
        .get_field::<MauGifContent>("content")
        .ok()
        .flatten()
        .is_some_and(|content| {
            content.info.as_ref().and_then(|info| info.gif) == Some(true)
                || content.gif == Some(true)
        })
}

/// Marks a message as carrying the video `video`: the file with the type its sender
/// states, whether it loops as a bridged GIF does, and its still picture if it has one.
/// Returns the summary text.
///
/// `sent` is the message's event as it was first sent; `None` while it is on its way.
/// Whether the video loops is read from it, for an edited message too, whose `video` is
/// what the edit says: ruma's content does not hold the bridge's mark.
fn attach_video(
    message: &mut Message,
    video: &VideoMessageEventContent,
    sent: Option<&Raw<AnySyncTimelineEvent>>,
) -> String {
    let info = video.info.as_deref();
    let summary = attach_media(
        message,
        MediaKind::Video,
        "🎞 ",
        &video.source,
        video.filename(),
        video.caption(),
        info.and_then(|i| i.size),
        info.and_then(|i| i.duration),
        None,
    );
    if let Some(file) = &mut message.file {
        file.mime = info
            .and_then(|i| i.mimetype.as_deref())
            .map(|mime| sanitize_line(mime).chars().take(MAX_STATED_TYPE).collect())
            .filter(|mime: &String| !mime.is_empty());
        file.gif_loop = sent.is_some_and(is_mau_gif);
    }
    if let Some(thumb_src) = info.and_then(|i| i.thumbnail_source.clone()) {
        let thumb_info = info.and_then(|i| i.thumbnail_info.as_deref());
        let dimensions = thumb_info
            .and_then(|ti| parse_dimensions(ti.width, ti.height))
            .or_else(|| info.and_then(|i| parse_dimensions(i.width, i.height)));
        let size = thumb_info.and_then(|ti| ti.size).map(u64::from);
        let name = message
            .file
            .as_ref()
            .map_or_else(|| "video".to_owned(), |f| f.name.clone());
        message.image = Some(ImageInfo {
            key: sanitize_line(&media_source_key(&thumb_src)),
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: thumb_src,
                thumbnail: None,
            })),
            name,
            caption: None,
            dimensions,
            size,
            mime: thumb_info.and_then(|ti| ti.mimetype.clone()),
            sticker: false,
            // A video's is of its preview picture.
            blurhash: blurhash(info.and_then(|i| i.blurhash.as_deref())),
            // It plays as a video, or not at all.
            animated: Some(false),
        });
    }
    summary
}

/// What the UI needs to show a picture. Everything in it comes from the sender.
pub(super) fn image_info(
    source: MediaSource,
    filename: &str,
    caption: Option<&str>,
    info: Option<&RumaImageInfo>,
) -> ImageInfo {
    let key = media_source_key(&source);
    let name = sanitize_line(filename);
    let dimensions = info.and_then(|info| parse_dimensions(info.width, info.height));
    let thumbnail = info.and_then(|info| {
        let size = info
            .thumbnail_info
            .as_ref()
            .and_then(|thumbnail| thumbnail.size)
            .map(u64::from);
        Some((info.thumbnail_source.clone()?, size))
    });
    ImageInfo {
        key: sanitize_line(&key),
        source: ImageSource::Matrix(Box::new(MediaRef {
            full: source,
            thumbnail,
        })),
        name: if name.trim().is_empty() {
            "image".to_owned()
        } else {
            name
        },
        caption: caption
            .map(sanitize)
            .filter(|caption| !caption.trim().is_empty()),
        dimensions,
        size: info.and_then(|info| info.size).map(u64::from),
        mime: info.and_then(|info| info.mimetype.clone()),
        sticker: false,
        blurhash: blurhash(info.and_then(|info| info.blurhash.as_deref())),
        animated: info.and_then(|info| info.is_animated),
    }
}

/// The blurred preview a sender put with a picture (`xyz.amorgan.blurhash`), if it is one:
/// anything else counts as none, and is not kept.
fn blurhash(text: Option<&str>) -> Option<BlurHash> {
    text.and_then(BlurHash::parse)
}

/// A sticker's picture, marked as one, and the line that stands for it where pictures
/// are not drawn. Its name is the event's `body`, made safe like a file's name.
pub(super) fn sticker_parts(
    content: &matrix_sdk::ruma::events::sticker::StickerEventContent,
) -> (ImageInfo, String) {
    let mut image = image_info(
        MediaSource::from(content.source.clone()),
        &content.body,
        None,
        Some(&content.info),
    );
    image.sticker = true;
    let body = format!("[sticker] {}", image.name);
    (image, body)
}

/// The text shown instead of a picture where pictures are not drawn.
fn image_fallback(image: &ImageInfo) -> String {
    match &image.caption {
        Some(caption) => format!("🖼  {}\n{caption}", image.name),
        None => format!("🖼  {}", image.name),
    }
}

fn system(message: &mut Message, text: String) {
    message.kind = MsgKind::System;
    message.body = text;
}

/// Whether a room's creation says it continues an older room (it was made by an
/// upgrade) whose id is a valid one. The line then leads back there, where the room's
/// own lineage agrees (it alone knows the room's id, and leaves out a room that names
/// itself; see `crate::replaced` and the timeline's layout).
pub(super) fn leads_back(creation: &RoomCreateEventContent) -> bool {
    creation
        .predecessor
        .as_ref()
        .is_some_and(|previous| crate::manage::checked_room_id(previous.room_id.as_str()).is_some())
}

/// [`leads_back`] for what the timeline says was set. Once it is deleted it leads nowhere.
fn continues_older(change: &AnyOtherStateEventContentChange) -> bool {
    matches!(
        change,
        AnyOtherStateEventContentChange::RoomCreate(StateEventContentChange::Original {
            content,
            ..
        }) if leads_back(content)
    )
}

/// A poll with its votes.
pub(super) struct Poll {
    pub(super) question: String,
    /// Whether the counts are shown while it is open.
    pub(super) disclosed: bool,
    pub(super) max_selections: u64,
    /// Each with its id and its text.
    pub(super) answers: Vec<(String, String)>,
    /// Who chose each answer, by its id.
    pub(super) votes: HashMap<String, Vec<OwnedUserId>>,
    pub(super) ended: bool,
    pub(super) edited: bool,
    /// Whether it can still be edited here: known in the chat alone.
    pub(super) editable: bool,
}

impl Poll {
    fn of(poll: &PollState, editable: bool) -> Self {
        let results = poll.results();
        Self {
            question: results.question,
            disclosed: matches!(results.kind, PollKind::Disclosed),
            max_selections: results.max_selections,
            answers: results
                .answers
                .into_iter()
                .map(|answer| (answer.id, answer.text))
                .collect(),
            votes: results.votes,
            ended: results.end_time.is_some(),
            edited: results.has_been_edited,
            editable,
        }
    }
}

pub(super) fn convert_poll(
    message: &mut Message,
    poll: Poll,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    // A poll is somebody else's event: more answers than a poll may have are dropped,
    // as are answers whose id is no id, and long texts are cut.
    const TEXT_CHARS: usize = 600;
    const ID_BYTES: usize = 255;
    let cut = |text: &str| -> String {
        sanitize_line(text.trim())
            .chars()
            .take(TEXT_CHARS)
            .collect()
    };
    let question = cut(&poll.question);
    let mut voters: HashSet<&UserId> = HashSet::new();
    let answers: Vec<crate::model::PollAnswer> = poll
        .answers
        .into_iter()
        .filter(|(id, _)| !id.is_empty() && id.len() <= ID_BYTES)
        .take(crate::modal::MAX_POLL_ANSWERS)
        .map(|(id, text)| {
            let mut votes = 0u32;
            let mut own_voted = false;
            if let Some(list) = poll.votes.get(&id) {
                for uid in list {
                    if ignored.contains(uid) {
                        continue;
                    }
                    votes = votes.saturating_add(1);
                    if uid == own {
                        own_voted = true;
                    }
                    voters.insert(uid);
                }
            }
            crate::model::PollAnswer {
                id,
                text: cut(&text),
                votes,
                own: own_voted,
            }
        })
        .collect();

    // Never include vote counts or voter totals in the plain-text fallback body so
    // undisclosed polls cannot leak results through search, quotes or plain rendering.
    let options: Vec<&str> = answers
        .iter()
        .map(|a| a.text.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    message.body = if options.is_empty() {
        format!("📊 {question}")
    } else {
        format!("📊 {question} ({})", options.join(" / "))
    };
    message.edited |= poll.edited;
    message.poll = Some(crate::model::PollInfo {
        question,
        disclosed: poll.disclosed,
        max_selections: poll.max_selections,
        answers,
        total_voters: voters.len() as u32,
        ended: poll.ended,
        editable: poll.editable && !poll.ended,
    });
}

#[cfg(test)]
mod tests;
