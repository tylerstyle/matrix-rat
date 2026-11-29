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
//! `Yielder` whenever [`YIELD_INTERVAL`] (~30 ms) has elapsed since the previous yield
//! across paging, UTD decryption retries, deduplication, aggregation, profile/member
//! loading, message conversion, and writing so progress paints and `Esc` cancellation
//! stays responsive without counted `setTimeout(0)` storms in background tabs.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local};
use futures::StreamExt;
use matrix_sdk::deserialized_responses::{
    EncryptionInfo, TimelineEvent, TimelineEventKind, UnsignedDecryptionResult,
    UnsignedEventLocation,
};
use matrix_sdk::encryption::backups::BackupState;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContentWithoutRelation, SyncUnstablePollStartEvent,
    UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::poll::{PollResponseData, compile_unstable_poll_results};
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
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
    member_names_yielding,
};
use crate::collect::{Cut, Span};
use crate::logsafe;
use crate::model::{
    DeletedBy, Deletion, ImageInfo, ImageSource, ItemRef, MediaKind, MediaRef, Message, MsgKind,
    Reaction, SendState, ThreadSummary,
};
use crate::rt;
use crate::text::{sanitize, sanitize_line, truncate};

/// Events requested per `/messages` call.
const PAGE_LIMIT: u32 = 100;
/// Hard ceiling on raw events fetched per archive so a room flooded with reactions or
/// edits cannot exhaust memory or loop indefinitely.
const MAX_RAW_EVENTS: usize = ARCHIVE_EVENTS * 10;
/// Maximum consecutive empty `/messages` pages with changing tokens before stopping.
const MAX_EMPTY_PAGES: usize = 20;
/// Maximum time to wait for server-side key backup downloads before retrying UTDs once.
const BACKUP_RETRY_BUDGET: Duration = Duration::from_secs(5);
/// Elapsed wall time between browser event-loop yields on `wasm32`.
#[cfg(target_family = "wasm")]
const YIELD_INTERVAL: Duration = Duration::from_millis(30);
/// Tight-loop iteration stride between elapsed-time yield checks.
pub(super) const YIELD_CHECK_STRIDE: usize = 64;

/// Elapsed-time yield helper for `wasm32` (no-op on native).
///
/// Yields only when [`YIELD_INTERVAL`] (~30 ms) has passed since the last yield so
/// foreground frames stay responsive while background tabs (where `setTimeout(0)`
/// throttles to >= 1 s) do not suffer counted-yield storms.
pub(super) struct Yielder {
    #[cfg(target_family = "wasm")]
    last: crate::time::Instant,
}

impl Yielder {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(target_family = "wasm")]
            last: crate::time::Instant::now(),
        }
    }

    /// Yields to the browser event loop on `wasm32` if [`YIELD_INTERVAL`] has elapsed.
    pub(super) async fn maybe_yield(&mut self) {
        #[cfg(target_family = "wasm")]
        if self.last.elapsed() >= YIELD_INTERVAL {
            rt::yield_turn().await;
            self.last = crate::time::Instant::now();
        }
    }
}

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
    let mut yielder = Yielder::new();

    let (mut raw_events, cut) = match span {
        Span::Loaded => {
            let (events, cut, _counted) = load_cached(room, &rules, progress, &mut yielder).await?;
            (events, cut)
        }
        Span::Days(_) | Span::Everything => {
            let fetched =
                fetch_backward(room, &rules, ARCHIVE_EVENTS, since, progress, &mut yielder).await;
            resolve_fetched_or_cached(fetched, || async {
                load_cached(room, &rules, progress, &mut yielder).await
            })
            .await?
        }
    };

    // Retry any UTD events once after waiting (bounded <= 5 s, Esc-cancellable) for
    // server-side key backup downloads triggered during paging.
    retry_utd_events(room, &mut raw_events, &mut yielder).await;

    // Aggregate raw events into compact items, yielding by elapsed time on wasm, then drop
    // `raw_events` before profile loading and Markdown rendering.
    let aggregated = aggregate_events(raw_events, &rules, &mut yielder).await;
    progress.tell(aggregated.items.len());

    let own = room.own_user_id().to_owned();
    let ignored = ignored.borrow().clone();
    let profiles = load_profiles(room, &aggregated.items, &mut yielder).await;
    let members = member_names_yielding(room, &mut yielder).await;

    // One pass from aggregated items into kept `Message`s (plus dropping `aggregated` and
    // `profiles` right after so their memory is freed before writing).
    let messages = build_messages(&aggregated, &profiles, &own, &ignored, &now, &mut yielder).await;
    drop(aggregated);
    drop(profiles);

    yielder.maybe_yield().await;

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
                    file,
                    messages,
                    &members,
                    since,
                    cut,
                    &room_name,
                    &now,
                    &stop,
                    &mut yielder,
                )
                .await?;
                Ok((crate::files::Saved::Path(path), count, cut))
            }
            ArchiveTarget::Bytes { name } => {
                let cap = usize::try_from(crate::files::LARGE_FILE).unwrap_or(usize::MAX);
                let (data, count, cut) = super::write_bytes_slice_async(
                    cap,
                    messages,
                    &members,
                    since,
                    cut,
                    &room_name,
                    &now,
                    &stop,
                    &mut yielder,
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

/// If the very first `/messages` page failed (offline, 5xx, 429), falls back to the room's
/// locally cached events with [`Cut::LoadFailed`]; if the cache has no displayable events
/// either, returns an error so no empty archive file is written.
async fn resolve_fetched_or_cached<F, Fut>(
    fetched: PagedBackward,
    load_fallback: F,
) -> Result<(Vec<TimelineEvent>, Option<Cut>)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(Vec<TimelineEvent>, Option<Cut>, usize)>>,
{
    if !fetched.first_page_failed {
        return Ok((fetched.events, fetched.cut));
    }
    match load_fallback().await {
        Ok((events, _cut, counted)) if counted > 0 => Ok((events, Some(Cut::LoadFailed))),
        _ => Err(anyhow!("could not load the room's messages")),
    }
}

/// Retries decryption once for any UTD events in `events` after giving server-side key
/// backup a bounded window (<= [`BACKUP_RETRY_BUDGET`]) to download this room's keys.
/// Because all `.await` points run inside the collector task, cancelling via `Esc`
/// aborts the wait immediately.
async fn retry_utd_events(room: &Room, events: &mut [TimelineEvent], yielder: &mut Yielder) {
    let utd_indices: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(idx, ev)| ev.kind.is_utd().then_some(idx))
        .collect();
    if utd_indices.is_empty() {
        return;
    }

    let started = crate::time::Instant::now();
    let backups = room.client().encryption().backups();

    if matches!(
        backups.state(),
        BackupState::Enabling | BackupState::Resuming
    ) {
        let remaining = BACKUP_RETRY_BUDGET.saturating_sub(started.elapsed());
        if !remaining.is_zero() {
            let states = backups.state_stream();
            futures::pin_mut!(states);
            let _ = rt::timeout(remaining, async {
                while let Some(Ok(state)) = states.next().await {
                    if matches!(
                        state,
                        BackupState::Enabled | BackupState::Disabling | BackupState::Unknown
                    ) {
                        break;
                    }
                }
            })
            .await;
        }
    }

    if backups.are_enabled().await {
        let remaining = BACKUP_RETRY_BUDGET.saturating_sub(started.elapsed());
        if !remaining.is_zero() {
            match rt::timeout(
                remaining,
                backups.download_room_keys_for_room(room.room_id()),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::debug!(
                        why = %logsafe::kind(&err),
                        "archive: could not download room keys from backup"
                    );
                }
                Err(_) => {
                    tracing::debug!("archive: timed out waiting for backup room keys");
                }
            }
        }
    }

    for (step, idx) in utd_indices.into_iter().enumerate() {
        if step > 0 && step.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if let Some(decrypted) = try_decrypt_utd(room, &events[idx]).await {
            events[idx] = decrypted;
        }
    }
}

async fn try_decrypt_utd(room: &Room, event: &TimelineEvent) -> Option<TimelineEvent> {
    if !event.kind.is_utd() {
        return None;
    }
    let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(enc))) =
        event.kind.raw().deserialize()
    else {
        return None;
    };
    enc.as_original()?;
    let decrypted = room
        .decrypt_event(
            event
                .kind
                .raw()
                .cast_ref_unchecked::<OriginalSyncRoomEncryptedEvent>(),
            None,
        )
        .await
        .ok()?;
    (!decrypted.kind.is_utd()).then_some(decrypted)
}

/// Reads the room's already-loaded events from `RoomEventCache` without contacting the
/// server and without creating a `TimelineFocus::Live` subscriber.
async fn load_cached(
    room: &Room,
    rules: &RoomVersionRules,
    progress: &Progress<'_>,
    yielder: &mut Yielder,
) -> Result<(Vec<TimelineEvent>, Option<Cut>, usize)> {
    let Some((cache, _drops)) = super::super::cache::room(room).await else {
        return Err(anyhow!("could not read the room's loaded messages"));
    };
    let events = cache
        .events()
        .await
        .map_err(|_| anyhow!("could not read the room's loaded messages"))?;
    let (kept, cut, counted) = cap_cached_events(events, rules, ARCHIVE_EVENTS, yielder).await;
    progress.tell(counted);
    yielder.maybe_yield().await;
    Ok((kept, cut, counted))
}

/// Keeps the newest slice of chronological cached `events` holding at most `most`
/// displayable timeline events, preserving any trailing edits/redactions/reactions.
async fn cap_cached_events(
    events: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    most: usize,
    yielder: &mut Yielder,
) -> (Vec<TimelineEvent>, Option<Cut>, usize) {
    let mut counted = 0usize;
    let mut start = 0usize;
    let mut cut = None;
    let mut seen = 0usize;
    for (idx, ev) in events.iter().enumerate().rev() {
        seen += 1;
        if seen.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if is_counted_event(ev, rules) {
            counted += 1;
            if counted == most {
                start = idx;
                for (j, earlier) in events[..idx].iter().enumerate() {
                    if j > 0 && j.is_multiple_of(YIELD_CHECK_STRIDE) {
                        yielder.maybe_yield().await;
                    }
                    if is_counted_event(earlier, rules) {
                        cut = Some(Cut::Limit);
                        break;
                    }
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

/// Output of [`page_backward_from`].
struct PagedBackward {
    events: Vec<TimelineEvent>,
    cut: Option<Cut>,
    first_page_failed: bool,
}

/// Pages `room.messages(MessagesOptions::backward())` back to `since` or `most`
/// displayable events, touching neither `RoomEventCache` nor `EventFocusedCache`.
async fn fetch_backward(
    room: &Room,
    rules: &RoomVersionRules,
    most: usize,
    since: Option<u64>,
    progress: &Progress<'_>,
    yielder: &mut Yielder,
) -> PagedBackward {
    page_backward_from(
        rules,
        most,
        since,
        yielder,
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
///
/// Strictly trims to at most `most` newest counted events when stopping at the limit.
async fn page_backward_from<F>(
    rules: &RoomVersionRules,
    most: usize,
    since: Option<u64>,
    yielder: &mut Yielder,
    mut on_progress: impl FnMut(usize),
    mut fetch_page: impl FnMut(Option<String>, u32) -> F,
) -> PagedBackward
where
    F: std::future::Future<Output = Option<RawPage>>,
{
    let mut raw: Vec<TimelineEvent> = Vec::new();
    let mut seen_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut counted_ts: Vec<Option<u64>> = Vec::new();
    let mut from: Option<String> = None;
    let mut empty_pages = 0usize;
    let mut pages_fetched = 0usize;
    let mut first_page_failed = false;

    let cut = loop {
        on_progress(counted_ts.len());
        let Some(page) = fetch_page(from.clone(), PAGE_LIMIT).await else {
            if pages_fetched == 0 {
                first_page_failed = true;
            }
            break Some(Cut::LoadFailed);
        };
        pages_fetched += 1;

        if page.chunk.is_empty() {
            empty_pages += 1;
        } else {
            empty_pages = 0;
        }

        let mut hit_limit = false;
        for (idx, ev) in page.chunk.into_iter().enumerate() {
            if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            let event_id = ev.event_id();
            let is_new = match event_id {
                Some(id) => seen_ids.insert(id.to_owned()),
                None => true,
            };
            if is_new && is_counted_event(&ev, rules) {
                if counted_ts.len() >= most {
                    hit_limit = true;
                    break;
                }
                counted_ts.push(event_timestamp_ms(&ev));
            }
            raw.push(ev);
        }

        on_progress(counted_ts.len());
        yielder.maybe_yield().await;

        if hit_limit {
            break Some(Cut::Limit);
        }
        if page.end.is_none() {
            break None;
        }
        // Matrix CS spec omits `end` at the start of a room; returning the same non-empty
        // token again is a stuck/broken server response rather than a complete room.
        if page.end.as_deref() == from.as_deref() {
            break Some(Cut::LoadFailed);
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
            break Some(Cut::LoadFailed);
        }
        from = page.end;
    };

    raw.reverse();
    PagedBackward {
        events: raw,
        cut,
        first_page_failed,
    }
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

/// Loads each distinct user's current room profile once via `Profile::load` (the same
/// `room.get_member_no_sync` lookup `Timeline` uses), yielding by elapsed time on `wasm32`.
async fn load_profiles(
    room: &Room,
    items: &[AggItem],
    yielder: &mut Yielder,
) -> HashMap<OwnedUserId, Profile> {
    let mut unique: Vec<OwnedUserId> = Vec::new();
    let mut seen: HashSet<OwnedUserId> = HashSet::new();
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if seen.insert(item.sender.clone()) {
            unique.push(item.sender.clone());
        }
        if let Some(by) = &item.redacted_by
            && seen.insert(by.clone())
        {
            unique.push(by.clone());
        }
        if let Some(latest) = item
            .thread_summary
            .as_ref()
            .and_then(|t| t.latest_sender.as_ref())
            && seen.insert(latest.clone())
        {
            unique.push(latest.clone());
        }
    }
    let mut profiles = HashMap::with_capacity(unique.len());
    for uid in unique {
        if let Some(profile) = Profile::load(room, &uid).await {
            profiles.insert(uid, profile);
        }
        yielder.maybe_yield().await;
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

#[derive(Clone)]
struct AggThreadSummary {
    replies: u32,
    latest_sender: Option<OwnedUserId>,
    latest_body: Option<String>,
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
    /// User who deleted this event (from `unsigned.redacted_because.sender` or a live
    /// `m.room.redaction` event), so namesake disambiguation learns their ID as before.
    redacted_by: Option<OwnedUserId>,
    /// Thread summary on a thread root, so namesake disambiguation learns the latest
    /// thread replier's ID as before.
    thread_summary: Option<AggThreadSummary>,
}

impl AggItem {
    fn new(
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
            reactions: Vec::new(),
            redacted_by: None,
            thread_summary: None,
        }
    }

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

    fn record_thread_reply(&mut self, sender: OwnedUserId, body: Option<String>) {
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

    fn redact(&mut self, by: Option<OwnedUserId>) {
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
                self.redacted_by = by;
            }
            AggKind::MembershipChange { display_name, .. } => {
                *display_name = None;
            }
            AggKind::Redacted => {
                if self.redacted_by.is_none() {
                    self.redacted_by = by;
                }
            }
            AggKind::ProfileChange | AggKind::OtherState(_) | AggKind::UnreadableEvent => {}
        }
    }
}

struct Aggregated {
    items: Vec<AggItem>,
    index_by_id: HashMap<OwnedEventId, usize>,
}

/// Deduplicates `raw_events` by `event_id` keeping the first copy's position and preferring
/// decrypted copies over UTD copies (same rule as `without_repeats` / `EventDedup`).
async fn dedup_raw_events(
    mut events: Vec<TimelineEvent>,
    yielder: &mut Yielder,
) -> Vec<TimelineEvent> {
    use std::collections::hash_map::Entry;
    let mut first: HashMap<OwnedEventId, usize> = HashMap::with_capacity(events.len());
    let mut stays = vec![true; events.len()];
    for at in 0..events.len() {
        if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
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
    for (idx, (ev, keep)) in events.into_iter().zip(stays).enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if keep {
            out.push(ev);
        }
    }
    out
}

fn default_edit_valid(orig: &AggItem, edit: &StoredEdit) -> bool {
    check_validity_of_replacement_events(
        &orig.raw,
        orig.encryption_info.as_deref(),
        &edit.raw,
        edit.encryption_info.as_deref(),
    )
    .is_ok()
}

/// Aggregates chronological (oldest-first) `raw_events` into timeline items, applying edits
/// (validated once per edit via `check_validity_of_replacement_events`), redactions (of
/// messages, edits, reactions, and poll responses), reactions (deduped per `(sender, key)`),
/// thread summaries, and polls.
async fn aggregate_events(
    raw_events: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    yielder: &mut Yielder,
) -> Aggregated {
    aggregate_events_with(raw_events, rules, yielder, default_edit_valid).await
}

async fn aggregate_events_with(
    raw_events: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    yielder: &mut Yielder,
    mut validate_edit: impl FnMut(&AggItem, &StoredEdit) -> bool,
) -> Aggregated {
    let raw_events = dedup_raw_events(raw_events, yielder).await;

    let mut items: Vec<AggItem> = Vec::with_capacity(raw_events.len());
    let mut index_by_id: HashMap<OwnedEventId, usize> = HashMap::with_capacity(raw_events.len());
    // Pending edits whose target event has not arrived yet; validated once when target arrives.
    let mut pending_edits: HashMap<OwnedEventId, Vec<StoredEdit>> = HashMap::new();
    // Already-validated standalone edits whose target event is in `items`.
    let mut valid_edits: HashMap<OwnedEventId, Vec<StoredEdit>> = HashMap::new();
    // Already-validated bundled edit per target event.
    let mut valid_bundled_edits: HashMap<OwnedEventId, StoredEdit> = HashMap::new();
    let mut reactions_by_target: HashMap<OwnedEventId, Vec<StoredReaction>> = HashMap::new();
    let mut agg_target: HashMap<OwnedEventId, (OwnedEventId, AggRefKind)> = HashMap::new();
    let mut redacted_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut redacted_by: HashMap<OwnedEventId, OwnedUserId> = HashMap::new();
    let mut pending_poll_responses: HashMap<OwnedEventId, Vec<PollResponseRecord>> = HashMap::new();
    let mut pending_poll_ends: HashMap<OwnedEventId, MilliSecondsSinceUnixEpoch> = HashMap::new();
    let mut pending_threads: HashMap<OwnedEventId, Vec<(OwnedUserId, Option<String>)>> =
        HashMap::new();

    for (step, ev) in raw_events.into_iter().enumerate() {
        if step > 0 && step.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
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
                    items.push(AggItem::new(
                        event_id,
                        sender,
                        timestamp,
                        raw,
                        encryption_info,
                        AggKind::UnreadableEvent,
                    ));
                }
                continue;
            }
        };

        let event_id = parsed.event_id().to_owned();
        let sender = parsed.sender().to_owned();
        let timestamp = parsed.origin_server_ts();

        if is_utd {
            // Matching matrix-sdk-ui: UTD items keep `in_reply_to: None` even if cleartext
            // `m.relates_to` is present on the outer encrypted envelope.
            let idx = items.len();
            index_by_id.insert(event_id.clone(), idx);
            let mut item = AggItem::new(
                event_id.clone(),
                sender,
                timestamp,
                raw,
                encryption_info,
                AggKind::UnableToDecrypt,
            );
            if redacted_ids.contains(&event_id) {
                item.redact(redacted_by.get(&event_id).cloned());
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
                    redacted_by
                        .entry(target_id.clone())
                        .or_insert_with(|| sender.clone());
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
                                if let Some(list) = pending_edits.get_mut(&parent_id) {
                                    list.retain(|e| e.event_id != target_id);
                                }
                                if let Some(list) = valid_edits.get_mut(&parent_id) {
                                    list.retain(|e| e.event_id != target_id);
                                }
                                if valid_bundled_edits
                                    .get(&parent_id)
                                    .is_some_and(|b| b.event_id == target_id)
                                {
                                    valid_bundled_edits.remove(&parent_id);
                                }
                                if let Some(&parent_idx) = index_by_id.get(&parent_id) {
                                    apply_winning_edit(
                                        &mut items[parent_idx],
                                        valid_edits
                                            .get(&parent_id)
                                            .map(Vec::as_slice)
                                            .unwrap_or(&[]),
                                        valid_bundled_edits.get(&parent_id),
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
                        items[idx].redact(Some(sender));
                    }
                } else {
                    // Redacted redaction event: shown as redacted, matching default_event_filter.
                    let deleter = extract_redacted_by(&raw);
                    let idx = items.len();
                    index_by_id.insert(event_id.clone(), idx);
                    let mut item = AggItem::new(
                        event_id,
                        sender,
                        timestamp,
                        raw,
                        encryption_info,
                        AggKind::Redacted,
                    );
                    item.redacted_by = deleter;
                    items.push(item);
                }
            }

            AnySyncTimelineEvent::MessageLike(msg_ev) => {
                let relations = msg_ev.relations();
                let event_type = msg_ev.event_type();
                let Some(content) = msg_ev.original_content() else {
                    // Already redacted on the server: hide redacted reactions, show everything else.
                    if event_type != MessageLikeEventType::Reaction {
                        let deleter = extract_redacted_by(&raw);
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id,
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Redacted,
                        );
                        item.redacted_by = deleter;
                        items.push(item);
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
                            let stored = StoredEdit {
                                event_id: event_id.clone(),
                                timestamp,
                                kind: EditKind::RoomMessage(re.new_content),
                                raw,
                                encryption_info,
                            };
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if !matches!(items[idx].kind, AggKind::Redacted)
                                    && validate_edit(&items[idx], &stored)
                                {
                                    agg_target
                                        .insert(event_id, (target_id.clone(), AggRefKind::Edit));
                                    let entry = valid_edits.entry(target_id.clone()).or_default();
                                    entry.push(stored);
                                    apply_winning_edit(
                                        &mut items[idx],
                                        entry.as_slice(),
                                        valid_bundled_edits.get(&target_id),
                                    );
                                }
                            } else {
                                agg_target.insert(event_id, (target_id.clone(), AggRefKind::Edit));
                                pending_edits.entry(target_id).or_default().push(stored);
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollStart(
                        UnstablePollStartEventContent::Replacement(re),
                    ) => {
                        let target_id = re.relates_to.event_id;
                        if !redacted_ids.contains(&event_id) {
                            let stored = StoredEdit {
                                event_id: event_id.clone(),
                                timestamp,
                                kind: EditKind::Poll(re.relates_to.new_content),
                                raw,
                                encryption_info,
                            };
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if !matches!(items[idx].kind, AggKind::Redacted)
                                    && validate_edit(&items[idx], &stored)
                                {
                                    agg_target
                                        .insert(event_id, (target_id.clone(), AggRefKind::Edit));
                                    let entry = valid_edits.entry(target_id.clone()).or_default();
                                    entry.push(stored);
                                    apply_winning_edit(
                                        &mut items[idx],
                                        entry.as_slice(),
                                        valid_bundled_edits.get(&target_id),
                                    );
                                }
                            } else {
                                agg_target.insert(event_id, (target_id.clone(), AggRefKind::Edit));
                                pending_edits.entry(target_id).or_default().push(stored);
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
                        let rel: Option<RelationWithoutReplacement> =
                            msg.relates_to.clone().and_then(|r| r.try_into().ok());
                        let thread_root = extract_thread_root(rel.as_ref());
                        let in_reply_to = extract_in_reply_to(rel);
                        let remove_fallback = if in_reply_to.is_some() {
                            RemoveReplyFallback::Yes
                        } else {
                            RemoveReplyFallback::No
                        };
                        msg.msgtype
                            .sanitize(HtmlSanitizerMode::Compat, remove_fallback);

                        if let Some(root_id) = thread_root {
                            let reply_body = Some(msg.msgtype.body().to_owned());
                            if let Some(&root_idx) = index_by_id.get(&root_id) {
                                items[root_idx].record_thread_reply(sender.clone(), reply_body);
                            } else {
                                pending_threads
                                    .entry(root_id)
                                    .or_default()
                                    .push((sender.clone(), reply_body));
                            }
                        }

                        let bundled =
                            extract_bundled_room_edit(relations, &raw, unsigned_enc.as_ref());
                        let bundled_thread = extract_bundled_thread_summary(&raw);

                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Message {
                                msgtype: msg.msgtype,
                            },
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            bundled,
                            &redacted_ids,
                            &redacted_by,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::Sticker(sticker) => {
                        let rel: Option<RelationWithoutReplacement> =
                            sticker.relates_to.clone().and_then(|r| r.try_into().ok());
                        if let Some(root_id) = extract_thread_root(rel.as_ref()) {
                            if let Some(&root_idx) = index_by_id.get(&root_id) {
                                items[root_idx].record_thread_reply(sender.clone(), None);
                            } else {
                                pending_threads
                                    .entry(root_id)
                                    .or_default()
                                    .push((sender.clone(), None));
                            }
                        }
                        let in_reply_to = extract_in_reply_to(rel);
                        let bundled_thread = extract_bundled_thread_summary(&raw);
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Sticker(Box::new(sticker)),
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            None,
                            &redacted_ids,
                            &redacted_by,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::UnstablePollStart(
                        UnstablePollStartEventContent::New(c),
                    ) => {
                        if let Some(root_id) = extract_thread_root(c.relates_to.as_ref()) {
                            if let Some(&root_idx) = index_by_id.get(&root_id) {
                                items[root_idx].record_thread_reply(sender.clone(), None);
                            } else {
                                pending_threads
                                    .entry(root_id)
                                    .or_default()
                                    .push((sender.clone(), None));
                            }
                        }
                        let in_reply_to = extract_in_reply_to(c.relates_to);
                        let bundled =
                            extract_bundled_poll_edit(relations, &raw, unsigned_enc.as_ref());
                        let bundled_thread = extract_bundled_thread_summary(&raw);
                        let mut poll = AggPoll::new(c.poll_start, c.text);
                        if let Some(resps) = pending_poll_responses.remove(&event_id) {
                            poll.responses.extend(resps);
                        }
                        if let Some(end_ts) = pending_poll_ends.remove(&event_id) {
                            poll.end_time = Some(end_ts);
                        }
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Poll(Box::new(poll)),
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            bundled,
                            &redacted_ids,
                            &redacted_by,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::CallInvite(_)
                    | AnyMessageLikeEventContent::RtcNotification(_) => {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Call,
                        );
                        if redacted_ids.contains(&event_id) {
                            item.redact(redacted_by.get(&event_id).cloned());
                        }
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::RoomEncrypted(_) => {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::UnsupportedMessage,
                        );
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            None,
                            &redacted_ids,
                            &redacted_by,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            yielder,
                        )
                        .await;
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
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind,
                        );
                        if redacted_ids.contains(&event_id) {
                            item.redact(redacted_by.get(&event_id).cloned());
                        }
                        items.push(item);
                    }

                    AnySyncStateEvent::BeaconInfo(beacon_ev) => {
                        let deleter = match &beacon_ev {
                            SyncStateEvent::Redacted(_) => extract_redacted_by(&raw),
                            SyncStateEvent::Original(_) => None,
                        };
                        let kind = match beacon_ev {
                            SyncStateEvent::Original(ev) if ev.content.live => {
                                AggKind::UnsupportedMessage
                            }
                            SyncStateEvent::Original(_) => continue,
                            SyncStateEvent::Redacted(_) => AggKind::Redacted,
                        };
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind,
                        );
                        item.redacted_by = deleter;
                        if redacted_ids.contains(&event_id) {
                            item.redact(redacted_by.get(&event_id).cloned());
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
                            items.push(AggItem::new(
                                event_id,
                                sender,
                                timestamp,
                                raw,
                                encryption_info,
                                AggKind::OtherState(et),
                            ));
                        }
                    }
                }
            }
        }
    }

    Aggregated { items, index_by_id }
}

#[allow(clippy::too_many_arguments)]
async fn apply_pending_on_insert(
    item: &mut AggItem,
    event_id: &OwnedEventId,
    bundled: Option<StoredEdit>,
    redacted_ids: &HashSet<OwnedEventId>,
    redacted_by: &HashMap<OwnedEventId, OwnedUserId>,
    reactions_by_target: &HashMap<OwnedEventId, Vec<StoredReaction>>,
    pending_edits: &mut HashMap<OwnedEventId, Vec<StoredEdit>>,
    valid_edits: &mut HashMap<OwnedEventId, Vec<StoredEdit>>,
    valid_bundled_edits: &mut HashMap<OwnedEventId, StoredEdit>,
    agg_target: &mut HashMap<OwnedEventId, (OwnedEventId, AggRefKind)>,
    pending_threads: &mut HashMap<OwnedEventId, Vec<(OwnedUserId, Option<String>)>>,
    validate_edit: &mut impl FnMut(&AggItem, &StoredEdit) -> bool,
    yielder: &mut Yielder,
) {
    if let Some(replies) = pending_threads.remove(event_id) {
        for (replier, body) in replies {
            item.record_thread_reply(replier, body);
        }
    }
    if redacted_ids.contains(event_id) {
        pending_edits.remove(event_id);
        item.redact(redacted_by.get(event_id).cloned());
        return;
    }
    if let Some(rxns) = reactions_by_target.get(event_id) {
        for r in rxns {
            item.add_reaction(&r.key, &r.sender);
        }
    }
    if let Some(pending) = pending_edits.remove(event_id) {
        let mut accepted = Vec::new();
        for (i, edit) in pending.into_iter().enumerate() {
            if i > 0 && i.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            if !redacted_ids.contains(&edit.event_id) && validate_edit(item, &edit) {
                accepted.push(edit);
            }
        }
        if !accepted.is_empty() {
            valid_edits
                .entry(event_id.clone())
                .or_default()
                .extend(accepted);
        }
    }
    if let Some(bundled) = bundled
        && !redacted_ids.contains(&bundled.event_id)
        && validate_edit(item, &bundled)
    {
        agg_target
            .entry(bundled.event_id.clone())
            .or_insert((event_id.clone(), AggRefKind::Edit));
        valid_bundled_edits.insert(event_id.clone(), bundled);
    }
    let edits = valid_edits.get(event_id).map(Vec::as_slice).unwrap_or(&[]);
    let bundled = valid_bundled_edits.get(event_id);
    if !edits.is_empty() || bundled.is_some() {
        apply_winning_edit(item, edits, bundled);
    }
}

/// Applies the winning already-validated edit (if any) for `item` in O(1), reverting
/// cleanly to `unedited_kind` when all edits were redacted.
fn apply_winning_edit(
    item: &mut AggItem,
    valid_standalone: &[StoredEdit],
    valid_bundled: Option<&StoredEdit>,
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

    let best_standalone = valid_standalone.last();
    let winner = match (best_standalone, valid_bundled) {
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

fn extract_thread_root(relates_to: Option<&RelationWithoutReplacement>) -> Option<OwnedEventId> {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma RelationWithoutReplacement"
    )]
    match relates_to? {
        RelationWithoutReplacement::Thread(thread) => Some(thread.event_id.clone()),
        _ => None,
    }
}

fn extract_redacted_by(raw: &Raw<AnySyncTimelineEvent>) -> Option<OwnedUserId> {
    #[derive(serde::Deserialize)]
    struct Unsigned {
        redacted_because: Option<Because>,
    }
    #[derive(serde::Deserialize)]
    struct Because {
        sender: Option<OwnedUserId>,
    }
    raw.get_field::<Unsigned>("unsigned")
        .ok()
        .flatten()
        .and_then(|u| u.redacted_because?.sender)
}

fn extract_bundled_thread_summary(raw: &Raw<AnySyncTimelineEvent>) -> Option<AggThreadSummary> {
    #[derive(serde::Deserialize)]
    struct Unsigned {
        #[serde(rename = "m.relations")]
        relations: Option<Relations>,
    }
    #[derive(serde::Deserialize)]
    struct Relations {
        #[serde(rename = "m.thread")]
        thread: Option<BundledThread>,
    }
    #[derive(serde::Deserialize)]
    struct BundledThread {
        #[serde(default)]
        count: u32,
        latest_event: Option<LatestEvent>,
    }
    #[derive(serde::Deserialize)]
    struct LatestEvent {
        sender: Option<OwnedUserId>,
        content: Option<LatestContent>,
    }
    #[derive(serde::Deserialize)]
    struct LatestContent {
        body: Option<String>,
    }
    let bundled = raw
        .get_field::<Unsigned>("unsigned")
        .ok()
        .flatten()?
        .relations?
        .thread?;
    if bundled.count == 0 {
        return None;
    }
    let (latest_sender, latest_body) = match bundled.latest_event {
        Some(ev) => (ev.sender, ev.content.and_then(|c| c.body)),
        None => (None, None),
    };
    Some(AggThreadSummary {
        replies: bundled.count,
        latest_sender,
        latest_body,
    })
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
    yielder: &mut Yielder,
) -> Vec<Message> {
    let mut messages = Vec::with_capacity(aggregated.items.len());
    for (idx, item) in aggregated.items.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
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

        if let Some(summary) = &item.thread_summary
            && summary.replies > 0
        {
            let (latest, latest_sender) = if let Some(sender_id) = &summary.latest_sender
                && !ignored.contains(sender_id)
            {
                let latest_profile = profile_details(profiles, sender_id);
                let text = summary
                    .latest_body
                    .as_deref()
                    .map(sanitize_line)
                    .unwrap_or_else(|| "a message".to_owned());
                (
                    Some((
                        sanitize_line(&convert::shown_name(&latest_profile, sender_id)),
                        truncate(text.trim(), 60),
                    )),
                    Some(sender_id.to_string()),
                )
            } else {
                (None, None)
            };
            message.thread = Some(ThreadSummary {
                replies: summary.replies,
                latest,
                latest_sender,
                unread: false,
                demo_replies: Vec::new(),
            });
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
            message.deleted = Some(Deletion {
                reason: None,
                by: match item.redacted_by.as_ref() {
                    Some(user) if user == &item.sender => DeletedBy::Sender,
                    Some(user) if user == own => DeletedBy::Us,
                    Some(user) => DeletedBy::Other {
                        user_id: user.to_string(),
                        name: sanitize_line(user.as_str()),
                    },
                    None => DeletedBy::Sender,
                },
            });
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
        let mut yielder = Yielder::new();

        // Empty room.
        let agg = aggregate_events(Vec::new(), &rules(), &mut yielder).await;
        assert!(agg.items.is_empty());
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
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
        let agg = aggregate_events(events, &rules(), &mut yielder).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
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
        let mut yielder = Yielder::new();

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

        let agg = aggregate_events(events, &rules(), &mut yielder).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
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
    async fn wrong_sender_edit_flood_validates_linearly() {
        let own = user_id!("@alice:example.org");
        let ignored = HashSet::new();
        let profiles = HashMap::new();
        let now = Local::now();
        let mut yielder = Yielder::new();

        const FORGED: usize = 3_000;
        let mut events = Vec::with_capacity(FORGED + 2);
        events.push(plain_ev(msg_json(
            "$orig",
            "@alice:example.org",
            AT,
            "original",
        )));
        events.push(plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$valid_edit",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 1,
            "content": {
                "msgtype": "m.text",
                "body": "* winner",
                "m.new_content": { "msgtype": "m.text", "body": "winner" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
            }
        })));
        for i in 0..FORGED {
            events.push(plain_ev(json!({
                "type": "m.room.message",
                "event_id": format!("$forged_{i}"),
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 2 + i as u64,
                "content": {
                    "msgtype": "m.text",
                    "body": format!("* forged {i}"),
                    "m.new_content": { "msgtype": "m.text", "body": format!("forged {i}") },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
                }
            })));
        }

        let mut checks = 0usize;
        let agg = aggregate_events_with(events, &rules(), &mut yielder, |orig, edit| {
            checks += 1;
            default_edit_valid(orig, edit)
        })
        .await;
        assert_eq!(
            checks,
            FORGED + 1,
            "each edit must be validated exactly once (linear), got {checks}"
        );
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].body, "winner");
        assert!(msgs[0].edited);
    }

    #[tokio::test]
    async fn redactions_of_messages_edits_and_duplicate_reactions() {
        let own = user_id!("@alice:example.org");
        let ignored = HashSet::new();
        let profiles = HashMap::new();
        let now = Local::now();
        let mut yielder = Yielder::new();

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
            // Message $m2 with a reaction, then $m2 itself is redacted by Carol.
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
                "sender": "@carol:example.org",
                "origin_server_ts": AT + 502,
                "redacts": "$m2",
                "content": { "redacts": "$m2" }
            })),
        ];

        let agg = aggregate_events(events, &rules(), &mut yielder).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
        assert_eq!(msgs.len(), 2);

        assert_eq!(msgs[0].body, "v1");
        assert!(msgs[0].edited);
        assert_eq!(msgs[0].reactions.len(), 1);
        assert_eq!(msgs[0].reactions[0].key, "👍");
        assert_eq!(msgs[0].reactions[0].count, 1);

        assert_eq!(msgs[1].kind, MsgKind::Redacted);
        assert!(msgs[1].reactions.is_empty());
        assert!(!msgs[1].edited);
        assert!(matches!(
            &msgs[1].deleted,
            Some(Deletion {
                by: DeletedBy::Other { user_id, .. },
                ..
            }) if user_id == "@carol:example.org"
        ));
    }

    #[tokio::test]
    async fn thread_replies_ignored_users_out_of_window_replies_and_utd_are_preserved() {
        let own = user_id!("@alice:example.org");
        let ignored: HashSet<OwnedUserId> = [user_id!("@troll:example.org").to_owned()]
            .into_iter()
            .collect();
        let profiles = HashMap::new();
        let now = Local::now();
        let mut yielder = Yielder::new();

        // UTD event carrying a cleartext `m.relates_to` reply: must NOT gain a `↪` line.
        let utd_reply_raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": "$secret_reply",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 5000,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "key",
                "device_id": "DEV",
                "session_id": "sess",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$root" } }
            }
        }))
        .unwrap();
        let utd_reply = TimelineEvent::from_utd(
            utd_reply_raw,
            UnableToDecryptInfo {
                session_id: Some("sess".to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        );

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
            utd_reply,
        ];

        let agg = aggregate_events(events, &rules(), &mut yielder).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
        assert_eq!(msgs.len(), 5);
        assert_eq!(msgs[0].body, "thread root");
        // Nit 3: root carries thread summary with latest replier for Namesakes.
        let thread = msgs[0].thread.as_ref().expect("thread summary on root");
        assert_eq!(thread.replies, 1);
        assert_eq!(thread.latest_sender.as_deref(), Some("@bob:example.org"));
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
        assert_eq!(msgs[4].reply_to, None);
        assert_eq!(msgs[4].reply_event, None);
        let (md, _) = render_messages(msgs, &[], None, None);
        let utd_block = md
            .split("\n\n")
            .find(|block| block.contains("*(could not be decrypted)*"))
            .expect("utd paragraph");
        assert!(
            !utd_block.contains('↪') && !utd_block.contains('>'),
            "UTD reply must not gain a reply quote line:\n{utd_block}"
        );
    }

    #[tokio::test]
    async fn page_backward_handles_forged_timestamp_limit_failure_and_stuck_token() {
        let r = rules();
        let day = 86_400_000u64;
        let since = AT - 7 * day;
        let mut yielder = Yielder::new();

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
        let res = page_backward_from(
            &r,
            ARCHIVE_EVENTS,
            Some(since),
            &mut yielder,
            |_| {},
            |_, _| {
                let next = pages.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(res.cut, None);
        assert!(!res.first_page_failed);
        assert_eq!(res.events.len(), 3 + OLDEST);
        // Reversed to oldest-first: $n3 is last.
        assert_eq!(
            res.events.last().unwrap().event_id().unwrap().as_str(),
            "$n3"
        );

        // 2. Reaching `most` strictly trims to exact `most` newest counted events + Cut::Limit.
        let p = std::sync::Mutex::new(vec![
            Some(RawPage {
                chunk: vec![
                    plain_ev(msg_json("$m5", "@a:x", AT, "5")),
                    plain_ev(msg_json("$m4", "@a:x", AT - 1, "4")),
                    plain_ev(msg_json("$m3", "@a:x", AT - 2, "3")),
                ],
                end: Some("p2".to_owned()),
            }),
            Some(RawPage {
                chunk: vec![
                    plain_ev(msg_json("$m2", "@a:x", AT - 3, "2")),
                    plain_ev(msg_json("$m1", "@a:x", AT - 4, "1")),
                    plain_ev(msg_json("$m0", "@a:x", AT - 5, "0")),
                ],
                end: None,
            }),
        ]);
        let res = page_backward_from(
            &r,
            4,
            None,
            &mut yielder,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(res.cut, Some(Cut::Limit));
        assert_eq!(res.events.len(), 4);
        assert_eq!(
            res.events.first().unwrap().event_id().unwrap().as_str(),
            "$m2"
        );
        assert_eq!(
            res.events.last().unwrap().event_id().unwrap().as_str(),
            "$m5"
        );

        // 3. Failure on second page yields Cut::LoadFailed while keeping already-loaded pages.
        let p = std::sync::Mutex::new(vec![
            Some(RawPage {
                chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
                end: Some("t2".to_owned()),
            }),
            None,
        ]);
        let res = page_backward_from(
            &r,
            100,
            None,
            &mut yielder,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(res.cut, Some(Cut::LoadFailed));
        assert!(!res.first_page_failed);
        assert_eq!(res.events.len(), 1);

        // 4. Stuck token (end == from) yields Cut::LoadFailed rather than claiming complete.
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
        let res = page_backward_from(
            &r,
            100,
            None,
            &mut yielder,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(res.cut, Some(Cut::LoadFailed));
        assert_eq!(res.events.len(), 1);

        // 5. MAX_EMPTY_PAGES consecutive empty pages with changing tokens yields Cut::LoadFailed.
        let mut empty_seq: Vec<Option<RawPage>> = (0..MAX_EMPTY_PAGES)
            .map(|i| {
                Some(RawPage {
                    chunk: Vec::new(),
                    end: Some(format!("tok_{i}")),
                })
            })
            .collect();
        empty_seq.insert(
            0,
            Some(RawPage {
                chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
                end: Some("tok_start".to_owned()),
            }),
        );
        let p = std::sync::Mutex::new(empty_seq);
        let res = page_backward_from(
            &r,
            100,
            None,
            &mut yielder,
            |_| {},
            |_, _| {
                let next = p.lock().unwrap().remove(0);
                async move { next }
            },
        )
        .await;
        assert_eq!(res.cut, Some(Cut::LoadFailed));
        assert_eq!(res.events.len(), 1);
    }

    #[tokio::test]
    async fn first_page_failure_falls_back_to_cached_or_errors_without_writing() {
        let r = rules();
        let mut yielder = Yielder::new();

        // First page fails immediately.
        let failed =
            page_backward_from(&r, 100, None, &mut yielder, |_| {}, |_, _| async { None }).await;
        assert!(failed.first_page_failed);
        assert!(failed.events.is_empty());

        // Case A: local cache has events -> falls back with Cut::LoadFailed.
        let cached_ev = plain_ev(msg_json("$cached", "@a:x", AT, "from cache"));
        let (evs, cut) =
            resolve_fetched_or_cached(failed, || async { Ok((vec![cached_ev], None, 1)) })
                .await
                .expect("should fall back to cached events");
        assert_eq!(cut, Some(Cut::LoadFailed));
        assert_eq!(evs.len(), 1);

        // Case B: local cache is empty -> returns Err and leaves no file in target dir.
        let failed2 =
            page_backward_from(&r, 100, None, &mut yielder, |_| {}, |_, _| async { None }).await;
        let dir = std::env::temp_dir().join(format!("mr-archive-m3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = crate::files::NewFile::create(&dir, "room.md").unwrap();
        let err = resolve_fetched_or_cached(failed2, || async { Ok((Vec::new(), None, 0)) })
            .await
            .expect_err("empty cache after first-page failure must error");
        drop(file);
        assert!(!err.to_string().is_empty());
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "failed archive must leave no file on disk"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dedup_keeps_first_position_and_prefers_decrypted_over_utd() {
        let mut yielder = Yielder::new();
        let events = vec![
            utd_ev("$x", "@a:x", AT),
            plain_ev(msg_json("$y", "@a:x", AT + 1, "middle")),
            plain_ev(msg_json("$x", "@a:x", AT, "decrypted!")),
            utd_ev("$x", "@a:x", AT),
        ];
        let deduped = dedup_raw_events(events, &mut yielder).await;
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].event_id().unwrap().as_str(), "$x");
        assert!(!deduped[0].kind.is_utd());
        assert_eq!(deduped[1].event_id().unwrap().as_str(), "$y");
    }
}
