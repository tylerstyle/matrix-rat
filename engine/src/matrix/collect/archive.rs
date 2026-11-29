//! Room archiving without touching the room's live timeline or event-focused cache
//! (Option A: `RoomEventCache::events()` for `Span::Loaded`, and
//! `room.messages(MessagesOptions::backward())` + local aggregation for `Span::Days` and
//! `Span::Everything`).
//!
//! Why not `TimelineFocus::Live` or `TimelineFocus::Event`?
//! - `TimelineFocus::Live` shares `RoomEventCache` with the open room, so every archive
//!   page lands in the open room's live timeline and triggers O(N^2) re-prepares.
//! - In `matrix-sdk-ui 0.20.0`, `TimelineFocus::Event` with `Automatic` mode drops
//!   `hide_threaded_events: false` (hiding all thread replies) and inserts into
//!   `Caches.event_focused` with no eviction on drop.
//! - `room.messages(MessagesOptions::backward())` already decrypts events (including
//!   returning `UnableToDecrypt` for undecryptable events) while touching neither
//!   `RoomEventCache` nor `EventFocusedCache`. All local state is freed as soon as the
//!   archive finishes or is cancelled.
//!
//! On `wasm32` (single-threaded browser page), work yields to the browser event loop via
//! `rt::yield_turn()` after every fetched page, every [`YIELD_EVERY`] events during
//! aggregation, between aggregation and writing, and every [`YIELD_EVERY`] messages while
//! writing so progress paints and `Esc` cancellation stays responsive.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local};
use matrix_sdk::deserialized_responses::{
    EncryptionInfo, TimelineEvent, TimelineEventKind, UnsignedDecryptionResult,
    UnsignedEventLocation,
};
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContentWithoutRelation, SyncUnstablePollStartEvent,
    UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::poll::{PollResponseData, compile_unstable_poll_results};
use matrix_sdk::ruma::events::room::encrypted::Relation as EncryptedRelation;
use matrix_sdk::ruma::events::room::member::MembershipChange as RumaMembershipChange;
use matrix_sdk::ruma::events::room::message::{
    MessageType, Relation, RelationWithoutReplacement, RoomMessageEventContent,
    RoomMessageEventContentWithoutRelation, SyncRoomMessageEvent,
};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::events::{
    AnyMessageLikeEventContent, AnySyncMessageLikeEvent, AnySyncStateEvent, AnySyncTimelineEvent,
    BundledMessageLikeRelations, MessageLikeEventType, SyncStateEvent,
};
use matrix_sdk::ruma::html::{HtmlSanitizerMode, RemoveReplyFallback};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedUserId, UInt, UserId};
use matrix_sdk::{Room, check_validity_of_replacement_events};
use matrix_sdk_ui::timeline::{MembershipChange, Profile, TimelineDetails, default_event_filter};
use tokio::sync::watch;

use super::super::convert;
use super::super::safety::IgnoredSet;
use super::{
    ARCHIVE_EVENTS, ArchiveTarget, Archived, OLDEST, PAGE_TIMEOUT, Progress, StopOnDrop,
    member_names,
};
use crate::collect::{Cut, Span};
use crate::logsafe;
use crate::model::{
    ImageInfo, ImageSource, ItemRef, MediaKind, MediaRef, Message, MsgKind, Reaction, SendState,
};
use crate::rt;
use crate::text::{sanitize, sanitize_line};

/// Events requested per `/messages` call.
const PAGE_LIMIT: u32 = 100;
/// Hard ceiling on raw events fetched per archive so a room flooded with reactions or
/// edits cannot exhaust memory or loop indefinitely.
const MAX_RAW_EVENTS: usize = ARCHIVE_EVENTS * 10;
/// Maximum consecutive empty `/messages` pages with changing tokens before stopping.
const MAX_EMPTY_PAGES: usize = 20;
/// Number of events/messages processed between browser event-loop yields on `wasm32`.
pub(super) const YIELD_EVERY: usize = 250;

/// Yields to the browser event loop on `wasm32`; no-op on native (where writing runs on
/// `spawn_blocking` and async work runs on multi-threaded tokio).
#[cfg(target_family = "wasm")]
pub(super) async fn maybe_yield() {
    rt::yield_turn().await;
}

#[cfg(not(target_family = "wasm"))]
pub(super) async fn maybe_yield() {}

/// Loads the messages of `room` as far back as `span` asks (without touching the open
/// room's live timeline) and writes them as Markdown into a new file or into memory.
pub(super) async fn archive(
    room: &Room,
    span: Span,
    to: crate::files::SaveTo,
    room_name: String,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
) -> Result<Archived> {
    let now = Local::now();
    archive_at(room, span, to, room_name, ignored, progress, now).await
}

/// [`archive`] with an explicit `now` timestamp (used by tests to compare Markdown
/// byte-for-byte against the legacy `Timeline` path).
pub(super) async fn archive_at(
    room: &Room,
    span: Span,
    to: crate::files::SaveTo,
    room_name: String,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
    now: DateTime<Local>,
) -> Result<Archived> {
    let name = crate::archive::file_name(&room_name, now.date_naive());
    let target = match to {
        crate::files::SaveTo::Dir(dir) => {
            // The file first: a folder that cannot be written to is reported at once, not
            // after the whole room was loaded. Nothing of it stays if this is given up.
            #[cfg(not(target_family = "wasm"))]
            let file =
                tokio::task::spawn_blocking(move || crate::files::NewFile::create(&dir, &name))
                    .await;
            #[cfg(target_family = "wasm")]
            let file = Ok::<_, rt::JoinError>(crate::files::NewFile::create(&dir, &name));
            let file = file
                .map_err(|_| anyhow!("could not write to the folder"))?
                .map_err(|err| anyhow!("could not write to the folder: {err}"))?;
            ArchiveTarget::File(file)
        }
        crate::files::SaveTo::Download => ArchiveTarget::Bytes {
            name: crate::files::safe_name(&name),
        },
    };

    let rules = room.clone_info().room_version_rules_or_default();
    let since = span.since(u64::try_from(now.timestamp_millis()).unwrap_or(0));

    let (raw_events, cut) = match span {
        Span::Loaded => load_cached(room, &rules, progress).await?,
        Span::Days(_) | Span::Everything => {
            fetch_backward(room, &rules, ARCHIVE_EVENTS, since, progress).await
        }
    };

    // Aggregate raw events into compact items, yielding periodically on wasm, then drop
    // `raw_events` before profile loading and Markdown rendering.
    let aggregated = aggregate_events(raw_events, &rules).await;
    progress.tell(aggregated.items.len());

    let own = room.own_user_id().to_owned();
    let ignored = ignored.borrow().clone();
    let profiles = load_profiles(room, &aggregated.items).await;
    let members = member_names(room).await;

    // One pass from aggregated items into kept `Message`s (plus dropping `aggregated` and
    // `profiles` right after so their memory is freed before writing).
    let messages = build_messages(&aggregated, &profiles, &own, &ignored, &now).await;
    drop(aggregated);
    drop(profiles);

    // Yield between aggregation and writing on wasm so UI updates and Esc cancellation
    // happen promptly before rendering starts.
    maybe_yield().await;

    let stop = Arc::new(AtomicBool::new(false));
    let _guard = StopOnDrop(stop.clone());

    #[cfg(not(target_family = "wasm"))]
    let (saved, count, cut) = {
        let stop = stop.clone();
        tokio::task::spawn_blocking(
            move || -> std::io::Result<(crate::files::Saved, usize, Option<Cut>)> {
                match target {
                    ArchiveTarget::File(file) => {
                        let (path, count) = super::write_slice(
                            file, messages, &members, since, cut, &room_name, &now, &stop,
                        )?;
                        Ok((crate::files::Saved::Path(path), count, cut))
                    }
                    ArchiveTarget::Bytes { name } => {
                        let cap = usize::try_from(crate::files::LARGE_FILE).unwrap_or(usize::MAX);
                        let (data, count, cut) = super::write_bytes_slice(
                            cap, messages, &members, since, cut, &room_name, &now, &stop,
                        )?;
                        Ok((
                            crate::files::Saved::Bytes {
                                name,
                                mime: "text/markdown".to_owned(),
                                data,
                            },
                            count,
                            cut,
                        ))
                    }
                }
            },
        )
        .await
        .map_err(|_| anyhow!("writing the file failed"))?
        .map_err(|err| anyhow!("could not write the file: {err}"))?
    };

    #[cfg(target_family = "wasm")]
    let (saved, count, cut) = {
        let written: std::io::Result<(crate::files::Saved, usize, Option<Cut>)> = match target {
            ArchiveTarget::File(file) => {
                let (path, count) = super::write_slice_async(
                    file, messages, &members, since, cut, &room_name, &now, &stop,
                )
                .await?;
                Ok((crate::files::Saved::Path(path), count, cut))
            }
            ArchiveTarget::Bytes { name } => {
                let cap = usize::try_from(crate::files::LARGE_FILE).unwrap_or(usize::MAX);
                let (data, count, cut) = super::write_bytes_slice_async(
                    cap, messages, &members, since, cut, &room_name, &now, &stop,
                )
                .await?;
                Ok((
                    crate::files::Saved::Bytes {
                        name,
                        mime: "text/markdown".to_owned(),
                        data,
                    },
                    count,
                    cut,
                ))
            }
        };
        written.map_err(|err| anyhow!("could not write the file: {err}"))?
    };

    Ok(Archived {
        saved,
        messages: count,
        cut,
    })
}

/// Reads the room's already-loaded events from `RoomEventCache` without contacting the
/// server and without creating a `TimelineFocus::Live` subscriber.
async fn load_cached(
    room: &Room,
    rules: &RoomVersionRules,
    progress: &Progress<'_>,
) -> Result<(Vec<TimelineEvent>, Option<Cut>)> {
    let Some((cache, _drops)) = super::super::cache::room(room).await else {
        return Err(anyhow!("could not read the room's loaded messages"));
    };
    let events = cache
        .events()
        .await
        .map_err(|_| anyhow!("could not read the room's loaded messages"))?;
    let (kept, cut, counted) = cap_cached_events(events, rules, ARCHIVE_EVENTS);
    progress.tell(counted);
    maybe_yield().await;
    Ok((kept, cut))
}

/// Keeps the newest slice of chronological cached `events` holding at most `most`
/// displayable timeline events, preserving any trailing edits/redactions/reactions.
fn cap_cached_events(
    events: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    most: usize,
) -> (Vec<TimelineEvent>, Option<Cut>, usize) {
    let mut counted = 0usize;
    let mut start = 0usize;
    let mut cut = None;
    for (idx, ev) in events.iter().enumerate().rev() {
        if is_counted_event(ev, rules) {
            counted += 1;
            if counted == most {
                start = idx;
                // Check whether any earlier displayable event exists before `idx`.
                if events[..idx].iter().any(|e| is_counted_event(e, rules)) {
                    cut = Some(Cut::Limit);
                }
                break;
            }
        }
    }
    if start == 0 {
        (events, cut, counted)
    } else {
        (events.into_iter().skip(start).collect(), cut, counted)
    }
}

/// One page returned by `/messages`, abstracted for unit testing.
struct RawPage {
    chunk: Vec<TimelineEvent>,
    end: Option<String>,
}

/// Pages `room.messages(MessagesOptions::backward())` back to `since` or `most`
/// displayable events, touching neither `RoomEventCache` nor `EventFocusedCache`.
async fn fetch_backward(
    room: &Room,
    rules: &RoomVersionRules,
    most: usize,
    since: Option<u64>,
    progress: &Progress<'_>,
) -> (Vec<TimelineEvent>, Option<Cut>) {
    page_backward_from(
        rules,
        most,
        since,
        |loaded| progress.tell(loaded),
        |from, limit| async move {
            let mut options = MessagesOptions::backward();
            options.limit = UInt::from(limit);
            options.from = from;
            match rt::timeout(PAGE_TIMEOUT, room.messages(options)).await {
                Ok(Ok(page)) => Some(RawPage {
                    chunk: page.chunk,
                    end: page.end,
                }),
                Ok(Err(err)) => {
                    tracing::debug!(
                        why = %logsafe::kind(&err),
                        "archive: could not load older messages"
                    );
                    None
                }
                Err(_) => {
                    tracing::debug!("archive: loading older messages timed out");
                    None
                }
            }
        },
    )
    .await
}

/// Pure backward paging driver (newest-first pages -> reversed to oldest-first).
async fn page_backward_from<F>(
    rules: &RoomVersionRules,
    most: usize,
    since: Option<u64>,
    mut on_progress: impl FnMut(usize),
    mut fetch_page: impl FnMut(Option<String>, u32) -> F,
) -> (Vec<TimelineEvent>, Option<Cut>)
where
    F: std::future::Future<Output = Option<RawPage>>,
{
    let mut raw: Vec<TimelineEvent> = Vec::new();
    let mut seen_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut counted_ts: Vec<Option<u64>> = Vec::new();
    let mut from: Option<String> = None;
    let mut empty_pages = 0usize;

    let cut = loop {
        on_progress(counted_ts.len());
        let Some(page) = fetch_page(from.clone(), PAGE_LIMIT).await else {
            break Some(Cut::LoadFailed);
        };

        if page.chunk.is_empty() {
            empty_pages += 1;
        } else {
            empty_pages = 0;
        }

        for ev in page.chunk {
            let event_id = ev.event_id();
            let is_new = match event_id {
                Some(id) => seen_ids.insert(id.to_owned()),
                None => true,
            };
            if is_new && is_counted_event(&ev, rules) {
                counted_ts.push(event_timestamp_ms(&ev));
            }
            raw.push(ev);
        }

        on_progress(counted_ts.len());
        maybe_yield().await;

        let at_start = page.end.is_none() || page.end.as_deref() == from.as_deref();
        if at_start {
            break None;
        }
        if let Some(since) = since
            && reaches_before_oldest(&counted_ts, since)
        {
            break None;
        }
        if counted_ts.len() >= most || raw.len() >= MAX_RAW_EVENTS {
            break Some(Cut::Limit);
        }
        if empty_pages >= MAX_EMPTY_PAGES {
            break None;
        }
        from = page.end;
    };

    raw.reverse();
    (raw, cut)
}

/// Whether the oldest [`OLDEST`] counted events (at the tail of `newest_first_ts`) were
/// all sent strictly before `since`. A single forged old timestamp does not stop paging.
fn reaches_before_oldest(newest_first_ts: &[Option<u64>], since: u64) -> bool {
    if newest_first_ts.len() < OLDEST {
        return false;
    }
    newest_first_ts[newest_first_ts.len() - OLDEST..]
        .iter()
        .all(|ts| ts.is_some_and(|at| at < since))
}

fn event_timestamp_ms(ev: &TimelineEvent) -> Option<u64> {
    if let Some(ts) = ev.timestamp {
        return Some(u64::from(ts.get()));
    }
    ev.kind
        .raw()
        .get_field::<MilliSecondsSinceUnixEpoch>("origin_server_ts")
        .ok()
        .flatten()
        .map(|ts| u64::from(ts.get()))
}

/// Whether `ev` would create a timeline item under `matrix-sdk-ui`'s `default_event_filter`
/// (displayable messages, state events, undecryptable events, non-reaction redactions).
/// Edits, reactions, redaction events, poll responses/ends, and redacted reactions do not
/// count towards [`ARCHIVE_EVENTS`].
fn is_counted_event(ev: &TimelineEvent, rules: &RoomVersionRules) -> bool {
    if ev.kind.is_utd() {
        return true;
    }
    match ev.kind.raw().deserialize() {
        Ok(event) => default_event_filter(&event, rules),
        // Failed-to-parse events become a fallback timeline item, matching Timeline.
        Err(_) => ev.event_id().is_some(),
    }
}

/// Loads each distinct sender's current room profile once via `Profile::load` (the same
/// `room.get_member_no_sync` lookup `Timeline` uses), yielding periodically on `wasm32`.
async fn load_profiles(room: &Room, items: &[AggItem]) -> HashMap<OwnedUserId, Profile> {
    let mut unique: Vec<OwnedUserId> = Vec::new();
    let mut seen: HashSet<OwnedUserId> = HashSet::new();
    for item in items {
        if seen.insert(item.sender.clone()) {
            unique.push(item.sender.clone());
        }
    }
    let mut profiles = HashMap::with_capacity(unique.len());
    for (idx, uid) in unique.into_iter().enumerate() {
        if let Some(profile) = Profile::load(room, &uid).await {
            profiles.insert(uid, profile);
        }
        if (idx + 1).is_multiple_of(YIELD_EVERY) {
            maybe_yield().await;
        }
    }
    profiles
}

// ----- Pure chronological aggregator ----------------------------------------------------

#[derive(Clone)]
enum EditKind {
    RoomMessage(RoomMessageEventContentWithoutRelation),
    Poll(NewUnstablePollStartEventContentWithoutRelation),
}

#[derive(Clone)]
struct StoredEdit {
    event_id: OwnedEventId,
    timestamp: MilliSecondsSinceUnixEpoch,
    kind: EditKind,
    raw: Raw<AnySyncTimelineEvent>,
    encryption_info: Option<Arc<EncryptionInfo>>,
}

#[derive(Clone)]
struct StoredReaction {
    event_id: OwnedEventId,
    key: String,
    sender: OwnedUserId,
}

#[derive(Clone, Copy)]
enum AggRefKind {
    Edit,
    Reaction,
    PollResponse,
}

type PollResponseRecord = (
    OwnedEventId,
    OwnedUserId,
    MilliSecondsSinceUnixEpoch,
    Vec<String>,
);

#[derive(Clone)]
struct AggPoll {
    poll_start: UnstablePollStartContentBlock,
    fallback_text: Option<String>,
    responses: Vec<PollResponseRecord>,
    end_time: Option<MilliSecondsSinceUnixEpoch>,
    has_been_edited: bool,
}

impl AggPoll {
    fn new(poll_start: UnstablePollStartContentBlock, fallback_text: Option<String>) -> Self {
        Self {
            poll_start,
            fallback_text,
            responses: Vec::new(),
            end_time: None,
            has_been_edited: false,
        }
    }

    fn apply_edit(&mut self, replacement: NewUnstablePollStartEventContentWithoutRelation) -> bool {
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
enum AggKind {
    Message {
        msgtype: MessageType,
    },
    Sticker(Box<StickerEventContent>),
    Poll(Box<AggPoll>),
    Redacted,
    UnableToDecrypt,
    MembershipChange {
        user_id: OwnedUserId,
        display_name: Option<String>,
        change: Option<MembershipChange>,
    },
    ProfileChange,
    OtherState(String),
    Call,
    UnsupportedMessage,
    UnreadableEvent,
}

struct AggItem {
    event_id: OwnedEventId,
    sender: OwnedUserId,
    timestamp: MilliSecondsSinceUnixEpoch,
    raw: Raw<AnySyncTimelineEvent>,
    encryption_info: Option<Arc<EncryptionInfo>>,
    kind: AggKind,
    /// Original (unedited) kind kept so redacting an edit reverts cleanly.
    unedited_kind: Option<Box<AggKind>>,
    in_reply_to: Option<OwnedEventId>,
    edited: bool,
    /// Active reactions in first-seen key order (`Vec` + `swap_remove` mirrors `IndexMap`).
    reactions: Vec<(String, Vec<OwnedUserId>)>,
}

impl AggItem {
    /// Text quoted when another message replies to this item, matching
    /// `EmbeddedEvent::content.as_message().map(|m| m.body())`.
    fn reply_quote_body(&self) -> Option<String> {
        if let AggKind::Message { msgtype } = &self.kind {
            Some(msgtype.body().to_owned())
        } else {
            None
        }
    }

    fn is_msg_like(&self) -> bool {
        matches!(
            self.kind,
            AggKind::Message { .. }
                | AggKind::Sticker(_)
                | AggKind::Poll(_)
                | AggKind::Redacted
                | AggKind::UnableToDecrypt
                | AggKind::UnsupportedMessage
        )
    }

    fn add_reaction(&mut self, key: &str, sender: &OwnedUserId) {
        if matches!(self.kind, AggKind::Redacted) {
            return;
        }
        if let Some((_, senders)) = self.reactions.iter_mut().find(|(k, _)| k == key) {
            if !senders.iter().any(|s| s == sender) {
                senders.push(sender.clone());
            }
        } else {
            self.reactions.push((key.to_owned(), vec![sender.clone()]));
        }
    }

    fn remove_reaction(&mut self, key: &str, sender: &UserId) {
        if let Some(pos) = self.reactions.iter().position(|(k, _)| k == key) {
            let senders = &mut self.reactions[pos].1;
            if let Some(s_pos) = senders.iter().position(|s| s == sender) {
                senders.swap_remove(s_pos);
            }
            if senders.is_empty() {
                self.reactions.swap_remove(pos);
            }
        }
    }

    fn redact(&mut self) {
        match &mut self.kind {
            AggKind::Message { .. }
            | AggKind::Sticker(_)
            | AggKind::Poll(_)
            | AggKind::UnableToDecrypt
            | AggKind::Call
            | AggKind::UnsupportedMessage => {
                self.kind = AggKind::Redacted;
                self.unedited_kind = None;
                self.in_reply_to = None;
                self.edited = false;
                self.reactions.clear();
            }
            AggKind::MembershipChange { display_name, .. } => {
                *display_name = None;
            }
            AggKind::Redacted
            | AggKind::ProfileChange
            | AggKind::OtherState(_)
            | AggKind::UnreadableEvent => {}
        }
    }
}

struct Aggregated {
    items: Vec<AggItem>,
    index_by_id: HashMap<OwnedEventId, usize>,
}

/// Deduplicates `raw_events` by `event_id` keeping the first copy's position and preferring
/// decrypted copies over UTD copies (same rule as `without_repeats` / `EventDedup`).
fn dedup_raw_events(mut events: Vec<TimelineEvent>) -> Vec<TimelineEvent> {
    use std::collections::hash_map::Entry;
    let mut first: HashMap<OwnedEventId, usize> = HashMap::with_capacity(events.len());
    let mut stays = vec![true; events.len()];
    for at in 0..events.len() {
        let Some(id) = events[at].event_id().map(ToOwned::to_owned) else {
            continue;
        };
        match first.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(at);
            }
            Entry::Occupied(slot) => {
                let kept = *slot.get();
                stays[at] = false;
                if convert::takes_over(events[kept].kind.is_utd(), events[at].kind.is_utd(), true) {
                    events.swap(kept, at);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(events.len());
    for (ev, keep) in events.into_iter().zip(stays) {
        if keep {
            out.push(ev);
        }
    }
    out
}

/// Aggregates chronological (oldest-first) `raw_events` into timeline items, applying edits
/// (validated via `check_validity_of_replacement_events`), redactions (of messages, edits,
/// reactions, and poll responses), reactions (deduped per `(sender, key)`), and polls.
async fn aggregate_events(raw_events: Vec<TimelineEvent>, rules: &RoomVersionRules) -> Aggregated {
    let raw_events = dedup_raw_events(raw_events);

    let mut items: Vec<AggItem> = Vec::with_capacity(raw_events.len());
    let mut index_by_id: HashMap<OwnedEventId, usize> = HashMap::with_capacity(raw_events.len());
    let mut standalone_edits: HashMap<OwnedEventId, Vec<StoredEdit>> = HashMap::new();
    let mut bundled_edits: HashMap<OwnedEventId, StoredEdit> = HashMap::new();
    let mut reactions_by_target: HashMap<OwnedEventId, Vec<StoredReaction>> = HashMap::new();
    let mut agg_target: HashMap<OwnedEventId, (OwnedEventId, AggRefKind)> = HashMap::new();
    let mut redacted_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut pending_poll_responses: HashMap<OwnedEventId, Vec<PollResponseRecord>> = HashMap::new();
    let mut pending_poll_ends: HashMap<OwnedEventId, MilliSecondsSinceUnixEpoch> = HashMap::new();

    for (step, ev) in raw_events.into_iter().enumerate() {
        if step > 0 && step.is_multiple_of(YIELD_EVERY) {
            maybe_yield().await;
        }

        let is_utd = ev.kind.is_utd();
        let encryption_info = ev.kind.encryption_info().cloned();
        let unsigned_enc = match &ev.kind {
            TimelineEventKind::Decrypted(d) => d.unsigned_encryption_info.clone(),
            TimelineEventKind::UnableToDecrypt { .. } | TimelineEventKind::PlainText { .. } => None,
        };
        let raw = ev.kind.raw().clone();

        let parsed = match raw.deserialize() {
            Ok(event) => event,
            Err(_) => {
                // Failed-to-parse events become a fallback timeline item, matching Timeline.
                if let (Some(event_id), Some(sender), Some(timestamp)) = (
                    ev.event_id().map(ToOwned::to_owned),
                    ev.kind.parse_sender(),
                    raw.get_field::<MilliSecondsSinceUnixEpoch>("origin_server_ts")
                        .ok()
                        .flatten()
                        .or(ev.timestamp),
                ) {
                    let idx = items.len();
                    index_by_id.insert(event_id.clone(), idx);
                    items.push(AggItem {
                        event_id,
                        sender,
                        timestamp,
                        raw,
                        encryption_info,
                        kind: AggKind::UnreadableEvent,
                        unedited_kind: None,
                        in_reply_to: None,
                        edited: false,
                        reactions: Vec::new(),
                    });
                }
                continue;
            }
        };

        let event_id = parsed.event_id().to_owned();
        let sender = parsed.sender().to_owned();
        let timestamp = parsed.origin_server_ts();

        if is_utd {
            let in_reply_to = if let AnySyncTimelineEvent::MessageLike(
                AnySyncMessageLikeEvent::RoomEncrypted(enc),
            ) = &parsed
            {
                enc.as_original().and_then(|o| {
                    extract_in_reply_to(o.content.relates_to.as_ref().and_then(|r| {
                        #[expect(
                            clippy::wildcard_enum_match_arm,
                            reason = "foreign ruma encrypted Relation"
                        )]
                        match r {
                            EncryptedRelation::Reply(reply) => {
                                Some(RelationWithoutReplacement::Reply(reply.clone()))
                            }
                            EncryptedRelation::Thread(thread) => {
                                Some(RelationWithoutReplacement::Thread(thread.clone()))
                            }
                            _ => None,
                        }
                    }))
                })
            } else {
                None
            };
            let idx = items.len();
            index_by_id.insert(event_id.clone(), idx);
            let mut item = AggItem {
                event_id: event_id.clone(),
                sender,
                timestamp,
                raw,
                encryption_info,
                kind: AggKind::UnableToDecrypt,
                unedited_kind: None,
                in_reply_to,
                edited: false,
                reactions: Vec::new(),
            };
            if redacted_ids.contains(&event_id) {
                item.redact();
            } else if let Some(rxns) = reactions_by_target.get(&event_id) {
                for r in rxns {
                    item.add_reaction(&r.key, &r.sender);
                }
            }
            items.push(item);
            continue;
        }

        match parsed {
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(red)) => {
                if let Some(target_id) = red.redacts(&rules.redaction).map(ToOwned::to_owned) {
                    redacted_ids.insert(target_id.clone());
                    if let Some((parent_id, ref_kind)) = agg_target.remove(&target_id) {
                        match ref_kind {
                            AggRefKind::Reaction => {
                                let mut removed_rxn = None;
                                if let Some(list) = reactions_by_target.get_mut(&parent_id)
                                    && let Some(pos) =
                                        list.iter().position(|r| r.event_id == target_id)
                                {
                                    removed_rxn = Some(list.remove(pos));
                                }
                                if let (Some(rxn), Some(&parent_idx)) =
                                    (removed_rxn, index_by_id.get(&parent_id))
                                {
                                    let still_has =
                                        reactions_by_target.get(&parent_id).is_some_and(|list| {
                                            list.iter()
                                                .any(|r| r.key == rxn.key && r.sender == rxn.sender)
                                        });
                                    if !still_has {
                                        items[parent_idx].remove_reaction(&rxn.key, &rxn.sender);
                                    }
                                }
                            }
                            AggRefKind::Edit => {
                                if let Some(list) = standalone_edits.get_mut(&parent_id) {
                                    list.retain(|e| e.event_id != target_id);
                                }
                                if bundled_edits
                                    .get(&parent_id)
                                    .is_some_and(|b| b.event_id == target_id)
                                {
                                    bundled_edits.remove(&parent_id);
                                }
                                if let Some(&parent_idx) = index_by_id.get(&parent_id) {
                                    reapply_edits(
                                        &mut items[parent_idx],
                                        standalone_edits
                                            .get(&parent_id)
                                            .map(Vec::as_slice)
                                            .unwrap_or(&[]),
                                        bundled_edits.get(&parent_id),
                                        &redacted_ids,
                                    );
                                }
                            }
                            AggRefKind::PollResponse => {
                                if let Some(&parent_idx) = index_by_id.get(&parent_id)
                                    && let AggKind::Poll(poll) = &mut items[parent_idx].kind
                                {
                                    poll.responses.retain(|(id, _, _, _)| id != &target_id);
                                }
                            }
                        }
                    } else if let Some(&idx) = index_by_id.get(&target_id) {
                        items[idx].redact();
                    }
                } else {
                    // Redacted redaction event: shown as redacted, matching default_event_filter.
                    let idx = items.len();
                    index_by_id.insert(event_id.clone(), idx);
                    items.push(AggItem {
                        event_id,
                        sender,
                        timestamp,
                        raw,
                        encryption_info,
                        kind: AggKind::Redacted,
                        unedited_kind: None,
                        in_reply_to: None,
                        edited: false,
                        reactions: Vec::new(),
                    });
                }
            }

            AnySyncTimelineEvent::MessageLike(msg_ev) => {
                let relations = msg_ev.relations();
                let event_type = msg_ev.event_type();
                let Some(content) = msg_ev.original_content() else {
                    // Already redacted on the server: hide redacted reactions, show everything else.
                    if event_type != MessageLikeEventType::Reaction {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        items.push(AggItem {
                            event_id,
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind: AggKind::Redacted,
                            unedited_kind: None,
                            in_reply_to: None,
                            edited: false,
                            reactions: Vec::new(),
                        });
                    }
                    continue;
                };

                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "foreign ruma AnyMessageLikeEventContent and MessageType"
                )]
                match content {
                    AnyMessageLikeEventContent::Reaction(c) => {
                        let target_id = c.relates_to.event_id;
                        let key = c.relates_to.key;
                        if !redacted_ids.contains(&event_id) {
                            agg_target.insert(
                                event_id.clone(),
                                (target_id.clone(), AggRefKind::Reaction),
                            );
                            reactions_by_target
                                .entry(target_id.clone())
                                .or_default()
                                .push(StoredReaction {
                                    event_id,
                                    key: key.clone(),
                                    sender: sender.clone(),
                                });
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                items[idx].add_reaction(&key, &sender);
                            }
                        }
                    }

                    AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent {
                        relates_to: Some(Relation::Replacement(re)),
                        ..
                    }) => {
                        let target_id = re.event_id;
                        if !redacted_ids.contains(&event_id) {
                            agg_target
                                .insert(event_id.clone(), (target_id.clone(), AggRefKind::Edit));
                            let entry = standalone_edits.entry(target_id.clone()).or_default();
                            if !entry.iter().any(|e| e.event_id == event_id) {
                                entry.push(StoredEdit {
                                    event_id,
                                    timestamp,
                                    kind: EditKind::RoomMessage(re.new_content),
                                    raw,
                                    encryption_info,
                                });
                            }
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                reapply_edits(
                                    &mut items[idx],
                                    standalone_edits
                                        .get(&target_id)
                                        .map(Vec::as_slice)
                                        .unwrap_or(&[]),
                                    bundled_edits.get(&target_id),
                                    &redacted_ids,
                                );
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollStart(
                        UnstablePollStartEventContent::Replacement(re),
                    ) => {
                        let target_id = re.relates_to.event_id;
                        if !redacted_ids.contains(&event_id) {
                            agg_target
                                .insert(event_id.clone(), (target_id.clone(), AggRefKind::Edit));
                            let entry = standalone_edits.entry(target_id.clone()).or_default();
                            if !entry.iter().any(|e| e.event_id == event_id) {
                                entry.push(StoredEdit {
                                    event_id,
                                    timestamp,
                                    kind: EditKind::Poll(re.relates_to.new_content),
                                    raw,
                                    encryption_info,
                                });
                            }
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                reapply_edits(
                                    &mut items[idx],
                                    standalone_edits
                                        .get(&target_id)
                                        .map(Vec::as_slice)
                                        .unwrap_or(&[]),
                                    bundled_edits.get(&target_id),
                                    &redacted_ids,
                                );
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollResponse(c) => {
                        let target_id = c.relates_to.event_id;
                        if !redacted_ids.contains(&event_id) {
                            agg_target.insert(
                                event_id.clone(),
                                (target_id.clone(), AggRefKind::PollResponse),
                            );
                            let resp = (event_id, sender, timestamp, c.poll_response.answers);
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if let AggKind::Poll(poll) = &mut items[idx].kind {
                                    poll.responses.push(resp);
                                }
                            } else {
                                pending_poll_responses
                                    .entry(target_id)
                                    .or_default()
                                    .push(resp);
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollEnd(c) => {
                        let target_id = c.relates_to.event_id;
                        if let Some(&idx) = index_by_id.get(&target_id) {
                            if let AggKind::Poll(poll) = &mut items[idx].kind
                                && poll.end_time.is_none()
                            {
                                poll.end_time = Some(timestamp);
                            }
                        } else {
                            pending_poll_ends.entry(target_id).or_insert(timestamp);
                        }
                    }

                    AnyMessageLikeEventContent::Beacon(_)
                    | AnyMessageLikeEventContent::RtcDecline(_) => {}

                    AnyMessageLikeEventContent::RoomMessage(mut msg) => {
                        if !matches!(
                            msg.msgtype,
                            MessageType::Audio(_)
                                | MessageType::Emote(_)
                                | MessageType::File(_)
                                | MessageType::Image(_)
                                | MessageType::Location(_)
                                | MessageType::Notice(_)
                                | MessageType::ServerNotice(_)
                                | MessageType::Text(_)
                                | MessageType::Video(_)
                                | MessageType::VerificationRequest(_)
                        ) {
                            continue;
                        }
                        let in_reply_to = extract_in_reply_to(
                            msg.relates_to.clone().and_then(|r| r.try_into().ok()),
                        );
                        let remove_fallback = if in_reply_to.is_some() {
                            RemoveReplyFallback::Yes
                        } else {
                            RemoveReplyFallback::No
                        };
                        msg.msgtype
                            .sanitize(HtmlSanitizerMode::Compat, remove_fallback);

                        if let Some(bundled) =
                            extract_bundled_room_edit(relations, &raw, unsigned_enc.as_ref())
                        {
                            agg_target
                                .entry(bundled.event_id.clone())
                                .or_insert((event_id.clone(), AggRefKind::Edit));
                            bundled_edits.insert(event_id.clone(), bundled);
                        }

                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind: AggKind::Message {
                                msgtype: msg.msgtype,
                            },
                            unedited_kind: None,
                            in_reply_to,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            &redacted_ids,
                            &reactions_by_target,
                            &standalone_edits,
                            &bundled_edits,
                        );
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::Sticker(sticker) => {
                        let in_reply_to = extract_in_reply_to(
                            sticker.relates_to.clone().and_then(|r| r.try_into().ok()),
                        );
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind: AggKind::Sticker(Box::new(sticker)),
                            unedited_kind: None,
                            in_reply_to,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            &redacted_ids,
                            &reactions_by_target,
                            &standalone_edits,
                            &bundled_edits,
                        );
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::UnstablePollStart(
                        UnstablePollStartEventContent::New(c),
                    ) => {
                        let in_reply_to = extract_in_reply_to(c.relates_to);
                        if let Some(bundled) =
                            extract_bundled_poll_edit(relations, &raw, unsigned_enc.as_ref())
                        {
                            agg_target
                                .entry(bundled.event_id.clone())
                                .or_insert((event_id.clone(), AggRefKind::Edit));
                            bundled_edits.insert(event_id.clone(), bundled);
                        }
                        let mut poll = AggPoll::new(c.poll_start, c.text);
                        if let Some(resps) = pending_poll_responses.remove(&event_id) {
                            poll.responses.extend(resps);
                        }
                        if let Some(end_ts) = pending_poll_ends.remove(&event_id) {
                            poll.end_time = Some(end_ts);
                        }
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind: AggKind::Poll(Box::new(poll)),
                            unedited_kind: None,
                            in_reply_to,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            &redacted_ids,
                            &reactions_by_target,
                            &standalone_edits,
                            &bundled_edits,
                        );
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::CallInvite(_)
                    | AnyMessageLikeEventContent::RtcNotification(_) => {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind: AggKind::Call,
                            unedited_kind: None,
                            in_reply_to: None,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        if redacted_ids.contains(&event_id) {
                            item.redact();
                        }
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::RoomEncrypted(_) => {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind: AggKind::UnsupportedMessage,
                            unedited_kind: None,
                            in_reply_to: None,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            &redacted_ids,
                            &reactions_by_target,
                            &standalone_edits,
                            &bundled_edits,
                        );
                        items.push(item);
                    }

                    // All other message-like events are filtered out by default_event_filter.
                    _ => {}
                }
            }

            AnySyncTimelineEvent::State(state_ev) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "foreign ruma AnySyncStateEvent"
                )]
                match state_ev {
                    AnySyncStateEvent::RoomMember(member_ev) => {
                        let kind = match member_ev {
                            SyncStateEvent::Original(ev) => {
                                let change = ev.membership_change();
                                if matches!(change, RumaMembershipChange::ProfileChanged { .. }) {
                                    AggKind::ProfileChange
                                } else {
                                    let mapped = map_membership_change(&change);
                                    let display_name = ev.content.displayname.or_else(|| {
                                        ev.unsigned.prev_content.and_then(|prev| prev.displayname)
                                    });
                                    AggKind::MembershipChange {
                                        user_id: ev.state_key,
                                        display_name,
                                        change: Some(mapped),
                                    }
                                }
                            }
                            SyncStateEvent::Redacted(ev) => AggKind::MembershipChange {
                                user_id: ev.state_key,
                                display_name: None,
                                change: None,
                            },
                        };
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind,
                            unedited_kind: None,
                            in_reply_to: None,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        if redacted_ids.contains(&event_id) {
                            item.redact();
                        }
                        items.push(item);
                    }

                    AnySyncStateEvent::BeaconInfo(beacon_ev) => {
                        let kind = match beacon_ev {
                            SyncStateEvent::Original(ev) if ev.content.live => {
                                AggKind::UnsupportedMessage
                            }
                            SyncStateEvent::Original(_) => continue,
                            SyncStateEvent::Redacted(_) => AggKind::Redacted,
                        };
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem {
                            event_id: event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind,
                            unedited_kind: None,
                            in_reply_to: None,
                            edited: false,
                            reactions: Vec::new(),
                        };
                        if redacted_ids.contains(&event_id) {
                            item.redact();
                        }
                        items.push(item);
                    }

                    other => {
                        let et = other.event_type().to_string();
                        if matches!(
                            et.as_str(),
                            "m.room.name"
                                | "m.room.topic"
                                | "m.room.avatar"
                                | "m.room.encryption"
                                | "m.room.create"
                        ) {
                            let idx = items.len();
                            index_by_id.insert(event_id.clone(), idx);
                            items.push(AggItem {
                                event_id,
                                sender,
                                timestamp,
                                raw,
                                encryption_info,
                                kind: AggKind::OtherState(et),
                                unedited_kind: None,
                                in_reply_to: None,
                                edited: false,
                                reactions: Vec::new(),
                            });
                        }
                    }
                }
            }
        }
    }

    Aggregated { items, index_by_id }
}

fn apply_pending_on_insert(
    item: &mut AggItem,
    event_id: &OwnedEventId,
    redacted_ids: &HashSet<OwnedEventId>,
    reactions_by_target: &HashMap<OwnedEventId, Vec<StoredReaction>>,
    standalone_edits: &HashMap<OwnedEventId, Vec<StoredEdit>>,
    bundled_edits: &HashMap<OwnedEventId, StoredEdit>,
) {
    if redacted_ids.contains(event_id) {
        item.redact();
        return;
    }
    if let Some(rxns) = reactions_by_target.get(event_id) {
        for r in rxns {
            item.add_reaction(&r.key, &r.sender);
        }
    }
    let edits = standalone_edits
        .get(event_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let bundled = bundled_edits.get(event_id);
    if !edits.is_empty() || bundled.is_some() {
        reapply_edits(item, edits, bundled, redacted_ids);
    }
}

/// Resolves the winning valid edit (if any) for `item` from its standalone edits and
/// optional bundled edit, reverting cleanly to `unedited_kind` when all edits are removed
/// or invalid.
fn reapply_edits(
    item: &mut AggItem,
    standalone: &[StoredEdit],
    bundled: Option<&StoredEdit>,
    redacted_ids: &HashSet<OwnedEventId>,
) {
    if matches!(item.kind, AggKind::Redacted) {
        return;
    }

    // Restore original content before picking the winning edit so removing an edit
    // reverts cleanly while keeping any poll responses/end_time intact.
    if let Some(unedited) = item.unedited_kind.take() {
        item.kind = match (*unedited, &item.kind) {
            (AggKind::Poll(mut base), AggKind::Poll(current)) => {
                base.responses = current.responses.clone();
                base.end_time = current.end_time;
                AggKind::Poll(base)
            }
            (base, _) => base,
        };
        item.edited = false;
    }

    let valid = |edit: &StoredEdit| -> bool {
        if redacted_ids.contains(&edit.event_id) {
            return false;
        }
        check_validity_of_replacement_events(
            &item.raw,
            item.encryption_info.as_deref(),
            &edit.raw,
            edit.encryption_info.as_deref(),
        )
        .is_ok()
    };

    let best_standalone = standalone.iter().rev().find(|e| valid(e));
    let best_bundled = bundled
        .filter(|b| !standalone.iter().any(|s| s.event_id == b.event_id))
        .filter(|b| valid(b));

    let winner = match (best_standalone, best_bundled) {
        (Some(s), Some(b)) => {
            if b.timestamp > s.timestamp {
                Some(b)
            } else {
                Some(s)
            }
        }
        (Some(s), None) => Some(s),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let Some(edit) = winner else {
        return;
    };

    let orig_snapshot = item.kind.clone();
    let applied = match (&edit.kind, &mut item.kind) {
        (EditKind::RoomMessage(new_content), AggKind::Message { msgtype }) => {
            let mut next = new_content.msgtype.clone();
            // Edits never carry reply fallback (matches `matrix-sdk-ui` `Message::apply_edit`).
            next.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::No);
            *msgtype = next;
            item.edited = true;
            true
        }
        (EditKind::Poll(new_content), AggKind::Poll(poll)) => {
            if poll.apply_edit(new_content.clone()) {
                item.edited = true;
                true
            } else {
                false
            }
        }
        _ => false,
    };
    if applied {
        item.unedited_kind = Some(Box::new(orig_snapshot));
    }
}

fn extract_in_reply_to(relates_to: Option<RelationWithoutReplacement>) -> Option<OwnedEventId> {
    match relates_to? {
        RelationWithoutReplacement::Reply(reply) => Some(reply.in_reply_to.event_id),
        // In a non-thread-focused live timeline (`is_thread_focus == false`), `Timeline`
        // keeps `thread.in_reply_to` even when `is_falling_back` is true.
        RelationWithoutReplacement::Thread(thread) => {
            thread.in_reply_to.map(|reply| reply.event_id)
        }
        _ => None,
    }
}

fn extract_bundled_edit_json(raw: &Raw<AnySyncTimelineEvent>) -> Option<Raw<AnySyncTimelineEvent>> {
    let unsigned: Raw<serde_json::Value> = raw.get_field("unsigned").ok()??;
    let relations: Raw<serde_json::Value> = unsigned.get_field("m.relations").ok()??;
    relations
        .get_field::<Raw<AnySyncTimelineEvent>>("m.replace")
        .ok()?
}

fn bundled_edit_encryption_info(
    unsigned_enc: Option<
        &std::collections::BTreeMap<UnsignedEventLocation, UnsignedDecryptionResult>,
    >,
) -> Option<Arc<EncryptionInfo>> {
    match unsigned_enc?.get(&UnsignedEventLocation::RelationsReplace)? {
        UnsignedDecryptionResult::Decrypted(info) => Some(info.clone()),
        UnsignedDecryptionResult::UnableToDecrypt(_) => None,
    }
}

fn extract_bundled_room_edit(
    relations: BundledMessageLikeRelations<AnySyncMessageLikeEvent>,
    raw: &Raw<AnySyncTimelineEvent>,
    unsigned_enc: Option<
        &std::collections::BTreeMap<UnsignedEventLocation, UnsignedDecryptionResult>,
    >,
) -> Option<StoredEdit> {
    let edit_raw = extract_bundled_edit_json(raw)?;
    let AnySyncMessageLikeEvent::RoomMessage(SyncRoomMessageEvent::Original(ev)) =
        *relations.replace?
    else {
        return None;
    };
    let Some(Relation::Replacement(re)) = ev.content.relates_to else {
        return None;
    };
    Some(StoredEdit {
        event_id: ev.event_id,
        timestamp: ev.origin_server_ts,
        kind: EditKind::RoomMessage(re.new_content),
        raw: edit_raw,
        encryption_info: bundled_edit_encryption_info(unsigned_enc),
    })
}

fn extract_bundled_poll_edit(
    relations: BundledMessageLikeRelations<AnySyncMessageLikeEvent>,
    raw: &Raw<AnySyncTimelineEvent>,
    unsigned_enc: Option<
        &std::collections::BTreeMap<UnsignedEventLocation, UnsignedDecryptionResult>,
    >,
) -> Option<StoredEdit> {
    let edit_raw = extract_bundled_edit_json(raw)?;
    let AnySyncMessageLikeEvent::UnstablePollStart(SyncUnstablePollStartEvent::Original(ev)) =
        *relations.replace?
    else {
        return None;
    };
    let UnstablePollStartEventContent::Replacement(re) = ev.content else {
        return None;
    };
    Some(StoredEdit {
        event_id: ev.event_id,
        timestamp: ev.origin_server_ts,
        kind: EditKind::Poll(re.relates_to.new_content),
        raw: edit_raw,
        encryption_info: bundled_edit_encryption_info(unsigned_enc),
    })
}

// ----- Converting aggregated items to `Message` (matching `convert::event_message`) -----

async fn build_messages(
    aggregated: &Aggregated,
    profiles: &HashMap<OwnedUserId, Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &DateTime<Local>,
) -> Vec<Message> {
    let mut messages = Vec::with_capacity(aggregated.items.len());
    for (idx, item) in aggregated.items.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_EVERY) {
            maybe_yield().await;
        }
        if let Some(message) = convert_agg_item(item, aggregated, profiles, own, ignored, now) {
            messages.push(message);
        }
    }
    messages
}

fn profile_details(
    profiles: &HashMap<OwnedUserId, Profile>,
    user: &UserId,
) -> TimelineDetails<Profile> {
    match profiles.get(user) {
        Some(p) => TimelineDetails::Ready(p.clone()),
        None => TimelineDetails::Unavailable,
    }
}

fn convert_agg_item(
    item: &AggItem,
    aggregated: &Aggregated,
    profiles: &HashMap<OwnedUserId, Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &DateTime<Local>,
) -> Option<Message> {
    let is_own = item.sender == own;
    if !is_own && ignored.contains(&item.sender) {
        return None;
    }

    let sender_profile = profile_details(profiles, &item.sender);
    let sender = convert::display_name(&sender_profile, &item.sender);
    let sender_ambiguous = convert::ambiguous(&sender_profile);
    let shown = convert::shown_name(&sender_profile, &item.sender);
    let when = convert::local_time(item.timestamp);

    let mut message = Message {
        id: item.event_id.to_string(),
        item: Some(ItemRef::Event(item.event_id.to_string())),
        state: SendState::Sent,
        time: when
            .map(|t| t.format("%H:%M").to_string())
            .unwrap_or_default(),
        day: when
            .map(|t| convert::day_label(&t, now))
            .unwrap_or_default(),
        sent_at: Some(u64::from(item.timestamp.get())),
        encrypted: item.encryption_info.is_some() || matches!(item.kind, AggKind::UnableToDecrypt),
        own: is_own,
        sender,
        sender_id: Some(item.sender.to_string()),
        sender_ambiguous,
        ..Message::default()
    };

    if item.is_msg_like() {
        message.reactions = item
            .reactions
            .iter()
            .filter_map(|(key, senders)| {
                let count = senders.iter().filter(|u| !ignored.contains(*u)).count() as u32;
                let ours = senders.iter().any(|u| u == own);
                (count > 0).then(|| Reaction {
                    key: key.clone(),
                    count,
                    own: ours,
                    failed: false,
                })
            })
            .collect();

        if let Some(reply_id) = &item.in_reply_to {
            message.reply_event = Some(reply_id.to_string());
            match aggregated
                .index_by_id
                .get(reply_id)
                .map(|&idx| &aggregated.items[idx])
            {
                Some(original) if ignored.contains(&original.sender) => {
                    message.reply_to =
                        Some((String::new(), "message from ignored user".to_owned()));
                }
                Some(original) => {
                    let orig_profile = profile_details(profiles, &original.sender);
                    message.reply_to = Some((
                        convert::shown_name(&orig_profile, &original.sender),
                        original
                            .reply_quote_body()
                            .unwrap_or_else(|| "a message".to_owned()),
                    ));
                    message.reply_sender = Some(original.sender.to_string());
                }
                None => {
                    message.reply_to = Some((String::new(), "an earlier message".to_owned()));
                }
            }
        }
    }

    match &item.kind {
        AggKind::Message { msgtype } => {
            message.edited = item.edited;
            #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MessageType")]
            {
                message.body = match msgtype {
                    MessageType::Emote(c) => {
                        message.kind = MsgKind::Emote;
                        message.html = c.formatted.as_ref().map(|f| f.body.clone());
                        c.body.clone()
                    }
                    MessageType::Text(c) => {
                        message.html = c.formatted.as_ref().map(|f| f.body.clone());
                        c.body.clone()
                    }
                    MessageType::Notice(c) => {
                        message.html = c.formatted.as_ref().map(|f| f.body.clone());
                        c.body.clone()
                    }
                    MessageType::Image(c) => {
                        let image = convert::image_info(
                            c.source.clone(),
                            c.filename(),
                            c.caption(),
                            c.info.as_deref(),
                        );
                        let text = convert::image_fallback(&image);
                        message.image = Some(image);
                        text
                    }
                    MessageType::File(c) => {
                        let size = c.info.as_ref().and_then(|info| info.size);
                        convert::attach_media(
                            &mut message,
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
                    MessageType::Video(c) => {
                        let info = c.info.as_deref();
                        let summary = convert::attach_media(
                            &mut message,
                            MediaKind::Video,
                            "🎞 ",
                            &c.source,
                            c.filename(),
                            c.caption(),
                            info.and_then(|i| i.size),
                            info.and_then(|i| i.duration),
                            None,
                        );
                        if let Some(thumb_src) = info.and_then(|i| i.thumbnail_source.clone()) {
                            let thumb_info = info.and_then(|i| i.thumbnail_info.as_deref());
                            let dimensions = thumb_info
                                .and_then(|ti| convert::parse_dimensions(ti.width, ti.height))
                                .or_else(|| {
                                    info.and_then(|i| convert::parse_dimensions(i.width, i.height))
                                });
                            let size = thumb_info.and_then(|ti| ti.size).map(u64::from);
                            let name = message
                                .file
                                .as_ref()
                                .map_or_else(|| "video".to_owned(), |f| f.name.clone());
                            message.image = Some(ImageInfo {
                                key: sanitize_line(&convert::media_source_key(&thumb_src)),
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
                            });
                        }
                        summary
                    }
                    MessageType::Audio(c) => {
                        let is_voice = c.voice.is_some();
                        let (kind, icon) = if is_voice {
                            (MediaKind::Voice, "🎤")
                        } else {
                            (MediaKind::Audio, "🔊")
                        };
                        let meta = convert::audio_meta(c);
                        let duration = meta.duration;
                        let waveform = convert::waveform_bars(&meta.waveform);
                        let size = c.info.as_ref().and_then(|info| info.size);
                        let summary = convert::attach_media(
                            &mut message,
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
                    MessageType::Location(c) => convert::format_location(c),
                    other => other.body().to_owned(),
                };
            }
        }

        AggKind::Sticker(sticker) => {
            let (image, body) = convert::sticker_parts(sticker);
            message.body = body;
            message.image = Some(image);
        }

        AggKind::Poll(poll) => {
            let compiled = compile_unstable_poll_results(
                &poll.poll_start,
                poll.responses
                    .iter()
                    .map(|(_, sender, ts, answers)| PollResponseData {
                        sender,
                        origin_server_ts: *ts,
                        selections: answers,
                    }),
                poll.end_time,
            );
            let votes: HashMap<String, Vec<OwnedUserId>> = compiled
                .into_iter()
                .map(|(id, users)| {
                    (
                        id.to_owned(),
                        users.into_iter().map(ToOwned::to_owned).collect(),
                    )
                })
                .collect();
            let disclosed = matches!(poll.poll_start.kind, PollKind::Disclosed);
            let answers: Vec<(String, String)> = poll
                .poll_start
                .answers
                .iter()
                .map(|a| (a.id.clone(), a.text.clone()))
                .collect();
            convert::convert_poll_parts(
                &mut message,
                &poll.poll_start.question.text,
                disclosed,
                poll.poll_start.max_selections.into(),
                answers,
                &votes,
                poll.end_time.is_some(),
                poll.has_been_edited,
                false,
                own,
                ignored,
            );
        }

        AggKind::Redacted => {
            message.kind = MsgKind::Redacted;
            message.body = "Message deleted".to_owned();
        }

        AggKind::UnableToDecrypt => {
            message.kind = MsgKind::Undecryptable;
            message.body.clear();
        }

        AggKind::MembershipChange {
            user_id,
            display_name,
            change,
        } => {
            let (name, who) = if user_id == &item.sender {
                (message.sender.clone(), shown.clone())
            } else {
                let name = display_name
                    .as_deref()
                    .map(sanitize_line)
                    .filter(|name| !crate::text::is_blank(name))
                    .unwrap_or_else(|| sanitize_line(user_id.localpart()));
                (name.clone(), name)
            };
            message.subject = Some((name, user_id.to_string()));
            let what = match change {
                Some(MembershipChange::Joined | MembershipChange::InvitationAccepted) => {
                    "joined".to_owned()
                }
                Some(MembershipChange::Left) => "left".to_owned(),
                Some(MembershipChange::Invited) => format!("was invited by {shown}"),
                Some(MembershipChange::InvitationRejected) => "declined the invitation".to_owned(),
                Some(MembershipChange::InvitationRevoked) => {
                    "had their invitation withdrawn".to_owned()
                }
                Some(MembershipChange::Kicked) => format!("was removed by {shown}"),
                Some(MembershipChange::Banned | MembershipChange::KickedAndBanned) => {
                    format!("was banned by {shown}")
                }
                Some(MembershipChange::Unbanned) => format!("was unbanned by {shown}"),
                Some(MembershipChange::Knocked) => "asked to join".to_owned(),
                _ => "changed membership".to_owned(),
            };
            message.kind = MsgKind::System;
            message.body = format!("{who} {what}");
        }

        AggKind::ProfileChange => {
            message.subject = Some((message.sender.clone(), item.sender.to_string()));
            message.kind = MsgKind::System;
            message.body = format!("{shown} updated their profile");
        }

        AggKind::OtherState(event_type) => {
            let what = match event_type.as_str() {
                "m.room.name" => "the room name",
                "m.room.topic" => "the topic",
                "m.room.avatar" => "the room picture",
                "m.room.encryption" => "encryption (now on)",
                "m.room.create" => {
                    message.subject = Some((message.sender.clone(), item.sender.to_string()));
                    message.kind = MsgKind::System;
                    message.body = format!("{shown} created the room");
                    return Some(sanitize_final(message));
                }
                _ => return None,
            };
            message.subject = Some((message.sender.clone(), item.sender.to_string()));
            message.kind = MsgKind::System;
            message.body = format!("{shown} changed {what}");
        }

        AggKind::Call => {
            message.subject = Some((message.sender.clone(), item.sender.to_string()));
            message.kind = MsgKind::System;
            message.body = format!("{shown} started a call");
        }

        AggKind::UnsupportedMessage => {
            message.body = "[unsupported message]".to_owned();
        }

        AggKind::UnreadableEvent => {
            message.kind = MsgKind::System;
            message.body = "An event this app cannot read".to_owned();
        }
    }

    Some(sanitize_final(message))
}

fn map_membership_change(change: &RumaMembershipChange<'_>) -> MembershipChange {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma MembershipChange"
    )]
    match change {
        RumaMembershipChange::None => MembershipChange::None,
        RumaMembershipChange::Error => MembershipChange::Error,
        RumaMembershipChange::Joined => MembershipChange::Joined,
        RumaMembershipChange::Left => MembershipChange::Left,
        RumaMembershipChange::Banned => MembershipChange::Banned,
        RumaMembershipChange::Unbanned => MembershipChange::Unbanned,
        RumaMembershipChange::Kicked => MembershipChange::Kicked,
        RumaMembershipChange::Invited => MembershipChange::Invited,
        RumaMembershipChange::KickedAndBanned => MembershipChange::KickedAndBanned,
        RumaMembershipChange::InvitationAccepted => MembershipChange::InvitationAccepted,
        RumaMembershipChange::InvitationRejected => MembershipChange::InvitationRejected,
        RumaMembershipChange::InvitationRevoked => MembershipChange::InvitationRevoked,
        RumaMembershipChange::Knocked => MembershipChange::Knocked,
        RumaMembershipChange::KnockAccepted => MembershipChange::KnockAccepted,
        RumaMembershipChange::KnockRetracted => MembershipChange::KnockRetracted,
        RumaMembershipChange::KnockDenied => MembershipChange::KnockDenied,
        _ => MembershipChange::NotImplemented,
    }
}

fn sanitize_final(mut message: Message) -> Message {
    message.sender = sanitize_line(&message.sender);
    message.body = sanitize(&message.body);
    if let Some((sender, quoted)) = &mut message.reply_to {
        *sender = sanitize_line(sender);
        *quoted = sanitize_line(quoted);
    }
    for reaction in &mut message.reactions {
        reaction.key = sanitize_line(&reaction.key);
    }
    message
}

#[cfg(test)]
mod tests {
    use matrix_sdk::deserialized_responses::{UnableToDecryptInfo, UnableToDecryptReason};
    use matrix_sdk::ruma::{RoomVersionId, user_id};
    use serde_json::{Value, json};

    use super::*;
    use crate::collect::tests::AT;

    fn rules() -> RoomVersionRules {
        RoomVersionId::V11.rules().unwrap()
    }

    fn plain_ev(val: Value) -> TimelineEvent {
        let raw: Raw<AnySyncTimelineEvent> =
            serde_json::from_value(val).expect("raw sync timeline event");
        TimelineEvent::from_plaintext(raw)
    }

    fn utd_ev(event_id: &str, sender: &str, ts: u64) -> TimelineEvent {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": event_id,
            "sender": sender,
            "origin_server_ts": ts,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "key",
                "device_id": "DEV",
                "session_id": "sess"
            }
        }))
        .unwrap();
        TimelineEvent::from_utd(
            raw,
            UnableToDecryptInfo {
                session_id: Some("sess".to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        )
    }

    fn msg_json(event_id: &str, sender: &str, ts: u64, body: &str) -> Value {
        json!({
            "type": "m.room.message",
            "event_id": event_id,
            "sender": sender,
            "origin_server_ts": ts,
            "content": {
                "msgtype": "m.text",
                "body": body
            }
        })
    }

    fn render_messages(
        messages: Vec<Message>,
        members: &[(String, String)],
        since: Option<u64>,
        cut: Option<Cut>,
    ) -> (String, usize) {
        let now = crate::collect::local(&chrono::Utc, AT).unwrap();
        let stop = AtomicBool::new(false);
        let (buf, count) = super::super::write_to_slice(
            Vec::new(),
            messages,
            members,
            since,
            cut,
            "Test Room",
            &now,
            &stop,
        )
        .unwrap();
        (String::from_utf8(buf).unwrap(), count)
    }

    #[tokio::test]
    async fn empty_room_and_state_only_room_archive_cleanly() {
        let own = user_id!("@alice:example.org");
        let ignored = HashSet::new();
        let profiles = HashMap::new();
        let now = Local::now();

        // Empty room.
        let agg = aggregate_events(Vec::new(), &rules()).await;
        assert!(agg.items.is_empty());
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now).await;
        let (md, count) = render_messages(msgs, &[], None, None);
        assert_eq!(count, 0);
        assert!(md.contains("No messages.\n"), "{md}");

        // State-only room (create + name + filtered power_levels + member join).
        let events = vec![
            plain_ev(json!({
                "type": "m.room.create",
                "event_id": "$create",
                "sender": "@alice:example.org",
                "origin_server_ts": AT,
                "state_key": "",
                "content": { "room_version": "11" }
            })),
            plain_ev(json!({
                "type": "m.room.power_levels",
                "event_id": "$pl",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 1,
                "state_key": "",
                "content": {}
            })),
            plain_ev(json!({
                "type": "m.room.name",
                "event_id": "$name",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 2,
                "state_key": "",
                "content": { "name": "Ops" }
            })),
            plain_ev(json!({
                "type": "m.room.member",
                "event_id": "$join",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 3,
                "state_key": "@bob:example.org",
                "content": { "membership": "join", "displayname": "Bob" }
            })),
        ];
        let agg = aggregate_events(events, &rules()).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now).await;
        assert_eq!(msgs.len(), 3);
        let (md, count) = render_messages(msgs, &[], None, None);
        assert_eq!(count, 3);
        assert!(md.contains("alice created the room"), "{md}");
        assert!(md.contains("alice changed the room name"), "{md}");
        assert!(md.contains("bob joined"), "{md}");
    }

    #[tokio::test]
    async fn edits_reply_edits_caption_edits_and_wrong_sender_edits() {
        let own = user_id!("@alice:example.org");
        let ignored = HashSet::new();
        let profiles = HashMap::new();
        let now = Local::now();

        let events = vec![
            plain_ev(msg_json("$orig", "@alice:example.org", AT, "original text")),
            // Reply to $orig with fallback that must be stripped.
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$reply",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 1000,
                "content": {
                    "msgtype": "m.text",
                    "body": "> <@alice:example.org> original text\n\ninitial reply",
                    "m.relates_to": { "m.in_reply_to": { "event_id": "$orig" } }
                }
            })),
            // Edit of $reply by Bob: must preserve in_reply_to and update body.
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$reply_edit",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 2000,
                "content": {
                    "msgtype": "m.text",
                    "body": "* updated reply",
                    "m.new_content": { "msgtype": "m.text", "body": "updated reply" },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$reply" }
                }
            })),
            // Unauthorized edit of $orig by Bob: MUST NOT apply.
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$forged_edit",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 3000,
                "content": {
                    "msgtype": "m.text",
                    "body": "* forged!",
                    "m.new_content": { "msgtype": "m.text", "body": "forged!" },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
                }
            })),
            // Valid edit of $orig by Alice: reply quote should see the edited body too.
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$orig_edit",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 4000,
                "content": {
                    "msgtype": "m.text",
                    "body": "* edited original",
                    "m.new_content": { "msgtype": "m.text", "body": "edited original" },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
                }
            })),
            // Image with caption, followed by caption edit.
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$img",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 5000,
                "content": {
                    "msgtype": "m.image",
                    "body": "old caption",
                    "filename": "cat.png",
                    "url": "mxc://example.org/cat"
                }
            })),
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$img_edit",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 6000,
                "content": {
                    "msgtype": "m.image",
                    "body": "* new caption",
                    "filename": "cat.png",
                    "url": "mxc://example.org/cat",
                    "m.new_content": {
                        "msgtype": "m.image",
                        "body": "new caption",
                        "filename": "cat.png",
                        "url": "mxc://example.org/cat"
                    },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$img" }
                }
            })),
        ];

        let agg = aggregate_events(events, &rules()).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now).await;
        assert_eq!(msgs.len(), 3);

        assert_eq!(msgs[0].body, "edited original");
        assert!(msgs[0].edited);

        assert_eq!(msgs[1].body, "updated reply");
        assert!(msgs[1].edited);
        assert_eq!(
            msgs[1].reply_to,
            Some(("alice".to_owned(), "edited original".to_owned()))
        );

        assert!(msgs[2].edited);
        let img = msgs[2].image.as_ref().unwrap();
        assert_eq!(img.name, "cat.png");
        assert_eq!(img.caption.as_deref(), Some("new caption"));
    }

    #[tokio::test]
    async fn redactions_of_messages_edits_and_duplicate_reactions() {
        let own = user_id!("@alice:example.org");
        let ignored = HashSet::new();
        let profiles = HashMap::new();
        let now = Local::now();

        let events = vec![
            plain_ev(msg_json("$m1", "@alice:example.org", AT, "keep me")),
            // Two edits on $m1, then the second edit is redacted -> reverts to edit 1.
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$e1",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 100,
                "content": {
                    "msgtype": "m.text",
                    "body": "* v1",
                    "m.new_content": { "msgtype": "m.text", "body": "v1" },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$m1" }
                }
            })),
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$e2",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 200,
                "content": {
                    "msgtype": "m.text",
                    "body": "* v2",
                    "m.new_content": { "msgtype": "m.text", "body": "v2" },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$m1" }
                }
            })),
            plain_ev(json!({
                "type": "m.room.redaction",
                "event_id": "$red_e2",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 300,
                "redacts": "$e2",
                "content": { "redacts": "$e2" }
            })),
            // Duplicate 👍 reactions from Bob; redacting one keeps count 1.
            plain_ev(json!({
                "type": "m.reaction",
                "event_id": "$r1",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 400,
                "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "👍" } }
            })),
            plain_ev(json!({
                "type": "m.reaction",
                "event_id": "$r2",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 401,
                "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "👍" } }
            })),
            plain_ev(json!({
                "type": "m.room.redaction",
                "event_id": "$red_r1",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 402,
                "redacts": "$r1",
                "content": { "redacts": "$r1" }
            })),
            // Single 🎉 reaction from Alice, then redacted -> gone.
            plain_ev(json!({
                "type": "m.reaction",
                "event_id": "$r3",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 403,
                "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "🎉" } }
            })),
            plain_ev(json!({
                "type": "m.room.redaction",
                "event_id": "$red_r3",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 404,
                "redacts": "$r3",
                "content": { "redacts": "$r3" }
            })),
            // Already-redacted reaction returned by /messages must NOT appear as deleted.
            plain_ev(json!({
                "type": "m.reaction",
                "event_id": "$redacted_rxn",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 405,
                "content": {},
                "unsigned": {
                    "redacted_because": {
                        "type": "m.room.redaction",
                        "event_id": "$red_of_rxn",
                        "sender": "@bob:example.org",
                        "origin_server_ts": AT + 406,
                        "redacts": "$redacted_rxn",
                        "content": { "redacts": "$redacted_rxn" }
                    }
                }
            })),
            // Message $m2 with a reaction, then $m2 itself is redacted.
            plain_ev(msg_json("$m2", "@bob:example.org", AT + 500, "delete me")),
            plain_ev(json!({
                "type": "m.reaction",
                "event_id": "$r_m2",
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 501,
                "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m2", "key": "❤️" } }
            })),
            plain_ev(json!({
                "type": "m.room.redaction",
                "event_id": "$red_m2",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 502,
                "redacts": "$m2",
                "content": { "redacts": "$m2" }
            })),
        ];

        let agg = aggregate_events(events, &rules()).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now).await;
        assert_eq!(msgs.len(), 2);

        assert_eq!(msgs[0].body, "v1");
        assert!(msgs[0].edited);
        assert_eq!(msgs[0].reactions.len(), 1);
        assert_eq!(msgs[0].reactions[0].key, "👍");
        assert_eq!(msgs[0].reactions[0].count, 1);

        assert_eq!(msgs[1].kind, MsgKind::Redacted);
        assert!(msgs[1].reactions.is_empty());
        assert!(!msgs[1].edited);
    }

    #[tokio::test]
    async fn thread_replies_ignored_users_out_of_window_replies_and_utd_are_preserved() {
        let own = user_id!("@alice:example.org");
        let ignored: HashSet<OwnedUserId> = [user_id!("@troll:example.org").to_owned()]
            .into_iter()
            .collect();
        let profiles = HashMap::new();
        let now = Local::now();

        let events = vec![
            plain_ev(msg_json("$root", "@alice:example.org", AT, "thread root")),
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$t1",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 1000,
                "content": {
                    "msgtype": "m.text",
                    "body": "inside thread",
                    "m.relates_to": {
                        "rel_type": "m.thread",
                        "event_id": "$root",
                        "is_falling_back": true,
                        "m.in_reply_to": { "event_id": "$root" }
                    }
                }
            })),
            plain_ev(msg_json(
                "$ignored_msg",
                "@troll:example.org",
                AT + 2000,
                "spam",
            )),
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$reply_ignored",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 3000,
                "content": {
                    "msgtype": "m.text",
                    "body": "replying to ignored",
                    "m.relates_to": { "m.in_reply_to": { "event_id": "$ignored_msg" } }
                }
            })),
            plain_ev(json!({
                "type": "m.room.message",
                "event_id": "$reply_outside",
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 4000,
                "content": {
                    "msgtype": "m.text",
                    "body": "replying outside window",
                    "m.relates_to": { "m.in_reply_to": { "event_id": "$older_not_fetched" } }
                }
            })),
            utd_ev("$secret", "@bob:example.org", AT + 5000),
        ];

        let agg = aggregate_events(events, &rules()).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now).await;
        assert_eq!(msgs.len(), 5);
        assert_eq!(msgs[0].body, "thread root");
        assert_eq!(msgs[1].body, "inside thread");
        assert_eq!(
            msgs[1].reply_to,
            Some(("alice".to_owned(), "thread root".to_owned()))
        );
        assert_eq!(msgs[2].body, "replying to ignored");
        assert_eq!(
            msgs[2].reply_to,
            Some((String::new(), "message from ignored user".to_owned()))
        );
        assert_eq!(msgs[3].body, "replying outside window");
        assert_eq!(
            msgs[3].reply_to,
            Some((String::new(), "an earlier message".to_owned()))
        );
        assert_eq!(msgs[4].kind, MsgKind::Undecryptable);
    }

    #[tokio::test]
    async fn page_backward_handles_forged_timestamp_limit_failure_and_stuck_token() {
        let r = rules();
        let day = 86_400_000u64;
        let since = AT - 7 * day;

        // 1. Single forged old timestamp does NOT end paging before OLDEST (5) old events.
        let page1 = vec![
            plain_ev(msg_json("$n3", "@a:x", AT, "newest")),
            plain_ev(msg_json("$forged", "@a:x", 1, "forged 1970")),
            plain_ev(msg_json("$n2", "@a:x", AT - day, "recent")),
        ];
        let page2: Vec<TimelineEvent> = (0..OLDEST)
            .map(|i| {
                plain_ev(msg_json(
                    &format!("$old{i}"),
                    "@a:x",
                    since - (i as u64 + 1) * 1000,
                    "old",
                ))
            })
            .collect();
        let pages = std::sync::Mutex::new(vec![
            Some(RawPage {
                chunk: page1,
                end: Some("t2".to_owned()),
            }),
            Some(RawPage {
                chunk: page2,
                end: Some("t3".to_owned()),
            }),
        ]);
        let (evs, cut) = page_backward_from(
            &r,
            ARCHIVE_EVENTS,
            Some(since),
            |_| {},
            |_, _| {
                let next = pages.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(cut, None);
        assert_eq!(evs.len(), 3 + OLDEST);
        // Reversed to oldest-first: $n3 is last.
        assert_eq!(evs.last().unwrap().event_id().unwrap().as_str(), "$n3");

        // 2. Reaching `most` with non-None `end` yields Cut::Limit.
        let p = std::sync::Mutex::new(vec![Some(RawPage {
            chunk: vec![
                plain_ev(msg_json("$a", "@a:x", AT, "a")),
                plain_ev(msg_json("$b", "@a:x", AT - 1, "b")),
            ],
            end: Some("more".to_owned()),
        })]);
        let (evs, cut) = page_backward_from(
            &r,
            2,
            None,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(cut, Some(Cut::Limit));
        assert_eq!(evs.len(), 2);

        // 3. Failure yields Cut::LoadFailed while keeping already-loaded pages.
        let p = std::sync::Mutex::new(vec![
            Some(RawPage {
                chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
                end: Some("t2".to_owned()),
            }),
            None,
        ]);
        let (evs, cut) = page_backward_from(
            &r,
            100,
            None,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(cut, Some(Cut::LoadFailed));
        assert_eq!(evs.len(), 1);

        // 4. Stuck token (end == from) stops cleanly without Cut::LoadFailed.
        let p = std::sync::Mutex::new(vec![
            Some(RawPage {
                chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
                end: Some("same".to_owned()),
            }),
            Some(RawPage {
                chunk: Vec::new(),
                end: Some("same".to_owned()),
            }),
        ]);
        let (evs, cut) = page_backward_from(
            &r,
            100,
            None,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(cut, None);
        assert_eq!(evs.len(), 1);
    }

    #[tokio::test]
    async fn dedup_keeps_first_position_and_prefers_decrypted_over_utd() {
        let events = vec![
            utd_ev("$x", "@a:x", AT),
            plain_ev(msg_json("$y", "@a:x", AT + 1, "middle")),
            plain_ev(msg_json("$x", "@a:x", AT, "decrypted!")),
            utd_ev("$x", "@a:x", AT),
        ];
        let deduped = dedup_raw_events(events);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].event_id().unwrap().as_str(), "$x");
        assert!(!deduped[0].kind.is_utd());
        assert_eq!(deduped[1].event_id().unwrap().as_str(), "$y");
    }
}
