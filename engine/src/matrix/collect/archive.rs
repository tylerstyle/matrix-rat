//! Room archiving without touching the room's live timeline or event-focused cache
//! (Option A: `RoomEventCache::events()` for `Span::Loaded`, and
//! `room.messages(MessagesOptions::backward())` + local aggregation for `Span::Days` and
//! `Span::Everything`).
//!
//! Why not `TimelineFocus::Live` or `TimelineFocus::Event`?
//! - `TimelineFocus::Live` shares `RoomEventCache` with the open room, so every archive
//!   page lands in the open room's live timeline and triggers O(N^2) re-prepares.
//! - `TimelineFocus::Event` with `Automatic` mode drops `hide_threaded_events: false`
//!   (hiding all thread replies outside a thread) and inserts into the event cache's
//!   `Caches.event_focused` with no eviction on drop.
//! - `room.messages(MessagesOptions::backward())` already decrypts events (including
//!   returning `UnableToDecrypt` for undecryptable events) while touching neither
//!   `RoomEventCache` nor `EventFocusedCache`. All local state is freed as soon as the
//!   archive finishes or is cancelled.
//!
//! On `wasm32` (single-threaded browser page), work yields to the browser event loop via
//! `Yielder` (backed by `MessageChannel`, never throttled `setTimeout(0)` or
//! `scheduler.yield()`) whenever [`YIELD_INTERVAL`] (~30 ms) has elapsed since the previous
//! yield or awaited fetch across paging, UTD decryption retries, deduplication,
//! aggregation, profile/member loading, message conversion, and writing so queued timers,
//! sync fetches, progress paints, and `Esc` cancellation stay responsive without hidden-tab
//! throttling stalls.

// Text here comes from others: it is cut with `get`, `split_once` and the like, which
// cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::{Stream, StreamExt};
use jiff::ZonedDateTime;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::{
    EncryptionInfo, TimelineEvent, TimelineEventKind, UnableToDecryptInfo,
    UnsignedDecryptionResult, UnsignedEventLocation,
};
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContentWithoutRelation, SyncUnstablePollStartEvent,
    UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::poll::{PollResponseData, compile_unstable_poll_results};
use matrix_sdk::ruma::events::room::encrypted::{
    EncryptedEventScheme, OriginalSyncRoomEncryptedEvent,
};
use matrix_sdk::ruma::events::room::member::{
    MembershipChange as RumaMembershipChange, MembershipState,
};
use matrix_sdk::ruma::events::room::message::{
    MessageType, Relation, RelationWithoutReplacement, RoomMessageEventContent,
    RoomMessageEventContentWithoutRelation, SyncRoomMessageEvent,
};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::events::{
    AnyMessageLikeEventContent, AnySyncMessageLikeEvent, AnySyncStateEvent, AnySyncTimelineEvent,
    BundledMessageLikeRelations, Mentions, MessageLikeEventType, StateEventType,
    SyncMessageLikeEvent, SyncStateEvent,
};
use matrix_sdk::ruma::html::{HtmlSanitizerMode, RemoveReplyFallback};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedUserId, RoomId, UInt, UserId,
};
use matrix_sdk_base::crypto::store::types::RoomKeyInfo;
use matrix_sdk_base::crypto::types::events::{CryptoContextInfo, UtdCause};
use matrix_sdk_ui::timeline::{MembershipChange, Profile, TimelineDetails, default_event_filter};
use tokio::sync::watch;

use super::super::convert::{self, Because, Deleter, Says};
use super::super::safety::IgnoredSet;
use super::super::source;
use super::{
    ARCHIVE_EVENTS, ArchiveTarget, Archived, OLDEST, PAGE_TIMEOUT, Progress, StopOnDrop,
    member_names_yielding,
};
use crate::archive::Stamp;
use crate::collect::{Cut, Span};
use crate::logsafe;
use crate::model::{ItemRef, Message, ThreadSummary};
use crate::rt;
use crate::text::{sanitize_line, truncate};

/// Events requested per `/messages` call.
pub(super) const PAGE_LIMIT: u32 = 100;
/// Hard ceiling on raw events fetched per archive so a room flooded with reactions or
/// edits cannot exhaust memory or loop indefinitely.
pub(super) const MAX_RAW_EVENTS: usize = ARCHIVE_EVENTS * 10;
/// Maximum consecutive empty `/messages` pages with changing tokens before stopping.
pub(super) const MAX_EMPTY_PAGES: usize = 20;
/// Maximum total time to wait after paging for per-session key backup downloads.
const BACKUP_RETRY_BUDGET: Duration = Duration::from_secs(5);
/// Stop waiting early if no needed room key arrives within this idle window.
const BACKUP_IDLE_TIMEOUT: Duration = Duration::from_secs(1);
/// How long an agent's messages wait at most for what tells why one cannot be read.
#[cfg(not(target_family = "wasm"))]
const DEVICE_TIMEOUT: Duration = Duration::from_secs(10);
/// Elapsed wall time between browser event-loop yields on `wasm32`.
#[cfg(target_family = "wasm")]
const YIELD_INTERVAL: Duration = Duration::from_millis(30);
/// Tight-loop iteration stride between elapsed-time yield checks.
pub(super) const YIELD_CHECK_STRIDE: usize = 64;

#[cfg(test)]
static LAST_UTD_RETRY_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);

/// How many events the last archive's paging left undecrypted, before its retry.
#[cfg(test)]
static LAST_UTD_AFTER_PAGING: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
static LAST_KEY_STREAM_LAGS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
static LAST_WAITED_FOR_KEYS: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static LAST_PAGES_FETCHED: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn last_utd_retry_attempts() -> usize {
    LAST_UTD_RETRY_ATTEMPTS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(super) fn last_key_stream_lags() -> usize {
    LAST_KEY_STREAM_LAGS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(super) fn last_utd_after_paging() -> usize {
    LAST_UTD_AFTER_PAGING.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(super) fn last_waited_for_keys() -> bool {
    LAST_WAITED_FOR_KEYS.load(Ordering::Relaxed)
}

/// For a test that goes by [`last_waited_for_keys`] while its archive is still at work: an
/// archive only begins it anew after its paging.
#[cfg(test)]
pub(super) fn forget_waited_for_keys() {
    LAST_WAITED_FOR_KEYS.store(false, Ordering::Relaxed);
}

#[cfg(test)]
pub(super) fn last_pages_fetched() -> usize {
    LAST_PAGES_FETCHED.load(Ordering::Relaxed)
}

/// Elapsed-time yield helper for `wasm32` (no-op on native).
///
/// Yields via [`rt::yield_turn`] (`MessageChannel`) only when [`YIELD_INTERVAL`] (~30 ms)
/// of synchronous work has passed since the last yield or awaited fetch.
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

    /// Resets the synchronous work timer after an awaited fetch/I/O call that already
    /// returned control to the event loop.
    pub(super) fn reset(&mut self) {
        #[cfg(target_family = "wasm")]
        {
            self.last = crate::time::Instant::now();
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

/// Resolves the output archive file name: prefers the dialog's pre-computed `explicit`
/// name (sanitized via [`crate::files::safe_name`]) so a minute or date rollover between
/// opening the dialog and starting the worker cannot change the file name.
fn resolve_archive_name(
    explicit: Option<&str>,
    room_name: &str,
    to: &crate::files::SaveTo,
    now: &ZonedDateTime,
) -> String {
    if let Some(name) = explicit.filter(|name| !name.is_empty()) {
        return crate::files::safe_name(name);
    }
    match to {
        crate::files::SaveTo::Dir(_) => crate::archive::file_name(room_name, now.date()),
        crate::files::SaveTo::Download => crate::files::safe_name(
            &crate::archive::file_name_with_time(room_name, now.datetime()),
        ),
    }
}

/// Loads the messages of `room` as far back as `span` asks (without touching the open
/// room's live timeline) and writes them as Markdown into a new file or into memory.
pub(super) async fn archive(
    room: &Room,
    span: Span,
    to: crate::files::SaveTo,
    room_name: String,
    file_name: Option<String>,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
) -> Result<Archived> {
    let now = Stamp::now();
    archive_with_name_at(room, span, to, room_name, file_name, ignored, progress, now).await
}

/// [`archive`] with an explicit `now` timestamp (used by tests to compare Markdown
/// byte-for-byte against the legacy `Timeline` path).
#[cfg(test)]
pub(super) async fn archive_at(
    room: &Room,
    span: Span,
    to: crate::files::SaveTo,
    room_name: String,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
    now: Stamp,
) -> Result<Archived> {
    archive_with_name_at(room, span, to, room_name, None, ignored, progress, now).await
}

#[expect(clippy::too_many_arguments)]
async fn archive_with_name_at(
    room: &Room,
    span: Span,
    to: crate::files::SaveTo,
    room_name: String,
    file_name: Option<String>,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
    now: Stamp,
) -> Result<Archived> {
    let name = resolve_archive_name(file_name.as_deref(), &room_name, &to, &now.at);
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
        crate::files::SaveTo::Download => ArchiveTarget::Bytes { name },
    };

    let rules = room.clone_info().room_version_rules_or_default();
    let since = span.since(u64::try_from(now.at.timestamp().as_millisecond()).unwrap_or(0));
    let mut yielder = Yielder::new();
    #[cfg(test)]
    LAST_PAGES_FETCHED.store(0, Ordering::Relaxed);

    // Always subscribe BEFORE paging so room keys arriving from ANY source (key backup
    // imports triggered by `room.messages`'s `AfterDecryptionFailure` AND to-device /
    // forwarded room keys) are observed. In the SDK
    // `backups::handle_downloaded_room_keys` calls `olm_machine.store().import_room_keys`
    // -> `CryptoStoreWrapper::save_inbound_group_sessions` -> `room_keys_received_sender`,
    // and to-device keys go through `CryptoStoreWrapper::save_changes` -> the same sender.
    // One source is silent: keys out of the stored device (`matrix::dehydrated`) are saved
    // into the crypto store directly. Those saved by the time a page is decrypted are used;
    // for one saved during the short wait below, the archive is made once more by hand.
    let mut key_stream = room
        .client()
        .encryption()
        .room_keys_received_stream()
        .await
        .map(Box::pin);
    yielder.reset();
    let mut arrived_sessions: HashSet<String> = HashSet::new();
    let mut stream_lagged = false;
    let mut stream_lag_count = 0usize;
    let room_id = room.room_id().to_owned();

    let (mut raw_events, cut, fetched_any_page, last_page_fetch) = match span {
        Span::Loaded => {
            let (events, cut, _counted) = load_cached(room, &rules, progress, &mut yielder).await?;
            (events, cut, false, None)
        }
        Span::Days(_) | Span::Everything => {
            let fetched = fetch_backward(
                room,
                &rules,
                ARCHIVE_EVENTS,
                since,
                progress,
                &mut yielder,
                key_stream.as_mut().map(Pin::as_mut),
                &room_id,
                &mut arrived_sessions,
                &mut stream_lagged,
                &mut stream_lag_count,
            )
            .await;
            let fetched_any_page = fetched.fetched_any_page;
            let last_page_fetch = fetched.last_page_fetch;
            let (events, cut) = resolve_fetched_or_cached(fetched, || async {
                load_cached(room, &rules, progress, &mut yielder).await
            })
            .await?;
            (events, cut, fetched_any_page, last_page_fetch)
        }
    };

    // Wait (ONLY when at least one page was fetched from the server and backups are enabled
    // right now; bounded <= 5 s, stopping early once all needed UTD sessions arrive or after
    // ~1 s idle measured from the last page fetch, Esc-cancellable) and retry UTD events
    // whose session key arrived (or all remaining UTDs after a broadcast lag). When no page
    // was fetched (`Span::Loaded` or the M3 cache fallback), do one local yielding decrypt
    // pass over cached UTDs without waiting.
    retry_utd_events(
        room,
        &mut raw_events,
        fetched_any_page,
        last_page_fetch,
        key_stream.as_mut().map(Pin::as_mut),
        &mut arrived_sessions,
        &mut stream_lagged,
        &mut stream_lag_count,
        &mut yielder,
    )
    .await;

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
    let messages = build_messages(
        &aggregated,
        &profiles,
        &own,
        &ignored,
        &now.at,
        &mut yielder,
    )
    .await;
    drop(aggregated);
    drop(profiles);

    yielder.maybe_yield().await;

    let stop = Arc::new(AtomicBool::new(false));
    let _guard = StopOnDrop(stop.clone());

    // One writer for both. In the browser it gives the page its turns; natively it has nobody
    // to wait for, and works through on a thread where writing to the disk may take its time.
    #[cfg(not(target_family = "wasm"))]
    let written = {
        let stop = stop.clone();
        tokio::task::spawn_blocking(move || {
            at_once(write(
                target,
                messages,
                &members,
                since,
                cut,
                &room_name,
                &now,
                &stop,
                &mut Yielder::new(),
            ))
        })
        .await
        .map_err(|_| anyhow!("writing the file failed"))?
    };
    #[cfg(target_family = "wasm")]
    let written = write(
        target,
        messages,
        &members,
        since,
        cut,
        &room_name,
        &now,
        &stop,
        &mut yielder,
    )
    .await;
    let (saved, count, cut) = written.map_err(|err| anyhow!("could not write the file: {err}"))?;

    Ok(Archived {
        saved,
        messages: count,
        cut,
    })
}

/// Writes the archive of `messages` to where it goes: what came of it, how many messages it
/// holds, and what it lacks.
#[allow(clippy::too_many_arguments)]
async fn write(
    target: ArchiveTarget,
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
    yielder: &mut Yielder,
) -> std::io::Result<(crate::files::Saved, usize, Option<Cut>)> {
    match target {
        ArchiveTarget::File(file) => {
            let (path, count) = super::write_slice(
                file, messages, members, since, cut, room_name, now, stop, yielder,
            )
            .await?;
            Ok((crate::files::Saved::Path(path), count, cut))
        }
        ArchiveTarget::Bytes { name } => {
            let cap = usize::try_from(crate::files::LARGE_FILE).unwrap_or(usize::MAX);
            let (data, count, cut) = super::write_bytes_slice(
                cap, messages, members, since, cut, room_name, now, stop, yielder,
            )
            .await?;
            let saved = crate::files::Saved::Bytes {
                name,
                mime: "text/markdown".to_owned(),
                data: data.into(),
            };
            Ok((saved, count, cut))
        }
    }
}

/// What the writer `work` comes to, on this thread and in one go: natively nothing in it ever
/// waits ([`Yielder`]). One that waits all the same is given up and is an error, so that
/// neither a thread stands still for it nor half an archive is taken for a whole one.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::disallowed_methods,
    reason = "nothing of the SDK is polled here, only the writer, which keeps no waker"
)]
pub(super) fn at_once<T>(work: impl Future<Output = std::io::Result<T>>) -> std::io::Result<T> {
    futures::FutureExt::now_or_never(work)
        .unwrap_or_else(|| Err(std::io::Error::other("the writer had to wait")))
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

fn utd_session_id(ev: &TimelineEvent) -> Option<String> {
    if let TimelineEventKind::UnableToDecrypt { utd_info, .. } = &ev.kind
        && let Some(id) = &utd_info.session_id
    {
        return Some(id.clone());
    }
    #[derive(serde::Deserialize)]
    struct Content {
        session_id: Option<String>,
    }
    ev.kind
        .raw()
        .get_field::<Content>("content")
        .ok()
        .flatten()
        .and_then(|c| c.session_id)
}

fn record_room_keys(
    room_id: &RoomId,
    keys: Vec<RoomKeyInfo>,
    arrived: &mut HashSet<String>,
    needed: Option<&HashSet<String>>,
) -> usize {
    let mut added = 0usize;
    for info in keys {
        if info.room_id == room_id
            && arrived.insert(info.session_id.clone())
            && needed.is_none_or(|set| set.contains(&info.session_id))
        {
            added += 1;
        }
    }
    added
}

async fn drain_ready_keys<S, E>(
    mut stream: Pin<&mut S>,
    room_id: &RoomId,
    arrived: &mut HashSet<String>,
    lagged: &mut bool,
    lag_count: &mut usize,
) -> usize
where
    S: Stream<Item = Result<Vec<RoomKeyInfo>, E>>,
{
    let mut added = 0usize;
    while let Some(item) = crate::wakers::next_now(stream.as_mut()).await {
        match item {
            Some(Ok(keys)) => added += record_room_keys(room_id, keys, arrived, None),
            Some(Err(_)) => {
                *lagged = true;
                *lag_count += 1;
            }
            None => break,
        }
    }
    added
}

/// Awaits `fut` while concurrently draining `key_stream` so the crypto store's 10-slot
/// `room_keys_received` broadcast channel does not lag during multi-session `/messages`
/// page fetches. Preserves `fut`'s own timeout and cancellation (`Esc`) semantics.
async fn await_while_draining_keys<Fut, S, E>(
    fut: Fut,
    key_stream: Option<Pin<&mut S>>,
    room_id: &RoomId,
    arrived: &mut HashSet<String>,
    lagged: &mut bool,
    lag_count: &mut usize,
) -> Fut::Output
where
    Fut: std::future::Future,
    S: Stream<Item = Result<Vec<RoomKeyInfo>, E>>,
{
    let mut fut = std::pin::pin!(fut);
    let Some(mut stream) = key_stream else {
        return fut.await;
    };
    loop {
        use futures::future::{Either, select};
        match select(fut.as_mut(), stream.as_mut().next()).await {
            Either::Left((out, _)) => return out,
            Either::Right((Some(Ok(keys)), _)) => {
                let _ = record_room_keys(room_id, keys, arrived, None);
            }
            Either::Right((Some(Err(_)), _)) => {
                *lagged = true;
                *lag_count += 1;
            }
            Either::Right((None, _)) => return fut.await,
        }
    }
}

/// Waits on `stream` (`room_keys_received_stream`, filtered to `room_id`) for room keys
/// matching `needed_sessions` from any source (backup downloads or to-device shares),
/// capped at `max_wait` total and stopping early as soon as every needed session has
/// arrived or no needed session arrives for `idle_wait` measured from `last_page_fetch`.
/// Marks `*lagged = true` on broadcast lag so callers fall back to retrying remaining UTDs.
/// Yields between rapid stream bursts and honours task cancellation (`Esc`) at every `.await`.
#[allow(clippy::too_many_arguments)]
async fn wait_for_room_keys<S, E>(
    mut stream: Pin<&mut S>,
    room_id: &RoomId,
    needed_sessions: &HashSet<String>,
    arrived: &mut HashSet<String>,
    lagged: &mut bool,
    lag_count: &mut usize,
    last_page_fetch: crate::time::Instant,
    max_wait: Duration,
    idle_wait: Duration,
    yielder: &mut Yielder,
) where
    S: Stream<Item = Result<Vec<RoomKeyInfo>, E>>,
{
    if needed_sessions.is_empty() {
        return;
    }
    #[cfg(test)]
    LAST_WAITED_FOR_KEYS.store(true, Ordering::Relaxed);
    let _ = drain_ready_keys(stream.as_mut(), room_id, arrived, lagged, lag_count).await;
    let total_needed = needed_sessions.len();
    let mut arrived_needed = needed_sessions
        .iter()
        .filter(|sid| arrived.contains(*sid))
        .count();
    if arrived_needed >= total_needed {
        return;
    }

    let started = crate::time::Instant::now();
    let mut last_activity = last_page_fetch;
    loop {
        if arrived_needed >= total_needed {
            break;
        }
        let total_rem = max_wait.saturating_sub(started.elapsed());
        let idle_rem = idle_wait.saturating_sub(last_activity.elapsed());
        let step = total_rem.min(idle_rem);
        if step.is_zero() {
            break;
        }
        let before_await = crate::time::Instant::now();
        match rt::timeout(step, stream.as_mut().next()).await {
            Ok(Some(Ok(keys))) => {
                if before_await.elapsed() >= Duration::from_millis(1) {
                    yielder.reset();
                } else {
                    yielder.maybe_yield().await;
                }
                let newly_needed = record_room_keys(room_id, keys, arrived, Some(needed_sessions));
                if newly_needed > 0 {
                    arrived_needed += newly_needed;
                    last_activity = crate::time::Instant::now();
                }
            }
            Ok(Some(Err(_lag))) => {
                *lagged = true;
                *lag_count += 1;
                if before_await.elapsed() >= Duration::from_millis(1) {
                    yielder.reset();
                } else {
                    yielder.maybe_yield().await;
                }
            }
            Ok(None) | Err(_) => {
                yielder.reset();
                break;
            }
        }
    }
}

/// Selects the indices of UTD events to retry: every remaining UTD when the key broadcast
/// stream lagged (so dropped notifications never skip a decryptable event), otherwise ONLY
/// UTD events whose `session_id` arrived in `arrived_sessions`.
fn utd_indices_to_retry(
    events: &[TimelineEvent],
    arrived_sessions: &HashSet<String>,
    lagged: bool,
) -> Vec<usize> {
    if !lagged && arrived_sessions.is_empty() {
        return Vec::new();
    }
    events
        .iter()
        .enumerate()
        .filter_map(|(idx, ev)| {
            if !ev.kind.is_utd() {
                return None;
            }
            if lagged {
                return Some(idx);
            }
            let sid = utd_session_id(ev)?;
            arrived_sessions.contains(&sid).then_some(idx)
        })
        .collect()
}

fn collect_needed_utd_sessions(events: &[TimelineEvent]) -> HashSet<String> {
    events
        .iter()
        .filter(|ev| ev.kind.is_utd())
        .filter_map(utd_session_id)
        .collect()
}

/// Retries decryption for UTD events in `events` whose Megolm session key arrived on
/// `room_keys_received_stream()` (from either backup downloads or to-device shares),
/// falling back to retrying all remaining UTDs if the broadcast stream lagged.
///
/// Waits ONLY when at least one page was fetched from the server (`fetched_any_page`) and
/// key backups are enabled after paging. When no page was fetched (`Span::Loaded` or the
/// M3 cache fallback), runs one bounded yielding decrypt pass over cached UTDs without
/// waiting so events whose keys are already in the crypto store still decrypt cleanly.
#[allow(clippy::too_many_arguments)]
async fn retry_utd_events<S, E>(
    room: &Room,
    events: &mut [TimelineEvent],
    fetched_any_page: bool,
    last_page_fetch: Option<crate::time::Instant>,
    mut key_stream: Option<Pin<&mut S>>,
    arrived_sessions: &mut HashSet<String>,
    stream_lagged: &mut bool,
    stream_lag_count: &mut usize,
    yielder: &mut Yielder,
) where
    S: Stream<Item = Result<Vec<RoomKeyInfo>, E>>,
{
    #[cfg(test)]
    {
        LAST_UTD_RETRY_ATTEMPTS.store(0, Ordering::Relaxed);
        LAST_KEY_STREAM_LAGS.store(*stream_lag_count, Ordering::Relaxed);
        LAST_WAITED_FOR_KEYS.store(false, Ordering::Relaxed);
        let undecrypted = events.iter().filter(|ev| ev.kind.is_utd()).count();
        LAST_UTD_AFTER_PAGING.store(undecrypted, Ordering::Relaxed);
    }

    let mut needed_sessions = collect_needed_utd_sessions(events);
    if needed_sessions.is_empty() {
        return;
    }

    // `Span::Loaded` and the M3 cache fallback never contact `/messages` and never wait
    // for network backup downloads, but still do one local yielding decrypt pass over
    // cached UTDs whose keys may already be in the store (e.g. missed by R2D2).
    if !fetched_any_page {
        let cached_utds = utd_indices_to_retry(events, arrived_sessions, true);
        decrypt_utd_indices(room, events, cached_utds, yielder).await;
        return;
    }

    let room_id = room.room_id();
    if let Some(stream) = key_stream.as_mut() {
        let _ = drain_ready_keys(
            stream.as_mut(),
            room_id,
            arrived_sessions,
            stream_lagged,
            stream_lag_count,
        )
        .await;
    }

    // If the broadcast stream lagged during paging, retry every UTD now so any dropped key
    // arrival decrypts immediately without waiting unnecessarily.
    if *stream_lagged {
        let lagged_indices = utd_indices_to_retry(events, arrived_sessions, true);
        decrypt_utd_indices(room, events, lagged_indices, yielder).await;
        needed_sessions = collect_needed_utd_sessions(events);
        if needed_sessions.is_empty() {
            #[cfg(test)]
            LAST_KEY_STREAM_LAGS.store(*stream_lag_count, Ordering::Relaxed);
            return;
        }
        *stream_lagged = false;
    }

    // Wait ONLY if some needed sessions are still missing and backups are enabled right
    // now (re-checked after paging so backups still resuming at start are caught).
    let missing_any = needed_sessions
        .iter()
        .any(|sid| !arrived_sessions.contains(sid));
    if missing_any && let Some(stream) = key_stream {
        let backup_enabled = room.client().encryption().backups().are_enabled().await;
        yielder.reset();
        if backup_enabled {
            wait_for_room_keys(
                stream,
                room_id,
                &needed_sessions,
                arrived_sessions,
                stream_lagged,
                stream_lag_count,
                last_page_fetch.unwrap_or_else(crate::time::Instant::now),
                BACKUP_RETRY_BUDGET,
                BACKUP_IDLE_TIMEOUT,
                yielder,
            )
            .await;
        }
    }

    #[cfg(test)]
    LAST_KEY_STREAM_LAGS.store(*stream_lag_count, Ordering::Relaxed);

    let to_retry = utd_indices_to_retry(events, arrived_sessions, *stream_lagged);
    decrypt_utd_indices(room, events, to_retry, yielder).await;
}

/// The one pass over what is loaded (as for [`Span::Loaded`]: no page was fetched), over
/// events the test keeps itself.
#[cfg(test)]
pub(super) async fn retry_loaded_utds(room: &Room, events: &mut [TimelineEvent]) {
    type NoKeys = futures::stream::Empty<Result<Vec<RoomKeyInfo>, std::convert::Infallible>>;
    retry_utd_events::<NoKeys, _>(
        room,
        events,
        false,
        None,
        None,
        &mut HashSet::new(),
        &mut false,
        &mut 0,
        &mut Yielder::new(),
    )
    .await;
}

pub(super) trait UtdDecrypter {
    async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent>;
}

struct RoomUtdDecrypter<'a>(&'a Room);

impl UtdDecrypter for RoomUtdDecrypter<'_> {
    async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent> {
        // Counted here, not in `decrypt_utd_indices_with`: a test's own decrypter (the
        // gallery's walk tests, running alongside) leaves the room tests' count alone.
        #[cfg(test)]
        LAST_UTD_RETRY_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
        try_decrypt_utd(self.0, event).await
    }
}

pub(super) async fn decrypt_utd_indices(
    room: &Room,
    events: &mut [TimelineEvent],
    indices: Vec<usize>,
    yielder: &mut Yielder,
) {
    let mut decrypter = RoomUtdDecrypter(room);
    decrypt_utd_indices_with(events, indices, yielder, &mut decrypter).await;
}

/// Groups candidate UTD `indices` by Megolm `session_id` and probes ONE event per session
/// first (the newest in chronological order, so forward-ratcheted keys still succeed);
/// retries the rest of that session ONLY if the probe decrypted.
///
/// Keeps decryption attempts — and the SDK's per-UTD background download tasks — at
/// O(sessions) when keys are missing, across every retry pass (Loaded/M3, lag, post-wait).
pub(super) async fn decrypt_utd_indices_with<D: UtdDecrypter>(
    events: &mut [TimelineEvent],
    indices: Vec<usize>,
    yielder: &mut Yielder,
    decrypter: &mut D,
) {
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    let mut by_session: Vec<Vec<usize>> = Vec::new();
    let mut ungrouped: Vec<usize> = Vec::new();
    for idx in indices {
        if let Some(sid) = utd_session_id(&events[idx]) {
            if let Some(&slot) = group_idx.get(&sid) {
                by_session[slot].push(idx);
            } else {
                group_idx.insert(sid, by_session.len());
                by_session.push(vec![idx]);
            }
        } else {
            ungrouped.push(idx);
        }
    }

    let mut attempts = 0usize;
    for mut group in by_session {
        let Some(probe_idx) = group.pop() else {
            continue;
        };
        if attempts > 0 && attempts.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        attempts += 1;
        let decrypted = decrypter.decrypt(&events[probe_idx]).await;
        yielder.reset();
        let Some(decrypted) = decrypted else {
            continue;
        };
        events[probe_idx] = decrypted;
        for idx in group.into_iter().rev() {
            if attempts > 0 && attempts.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            attempts += 1;
            let decrypted = decrypter.decrypt(&events[idx]).await;
            yielder.reset();
            if let Some(decrypted) = decrypted {
                events[idx] = decrypted;
            }
        }
    }
    for idx in ungrouped {
        if attempts > 0 && attempts.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        attempts += 1;
        let decrypted = decrypter.decrypt(&events[idx]).await;
        yielder.reset();
        if let Some(decrypted) = decrypted {
            events[idx] = decrypted;
        }
    }
}

pub(super) async fn try_decrypt_utd(room: &Room, event: &TimelineEvent) -> Option<TimelineEvent> {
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
        yielder.reset();
        return Err(anyhow!("could not read the room's loaded messages"));
    };
    yielder.reset();
    let events = cache
        .events()
        .await
        .map_err(|_| anyhow!("could not read the room's loaded messages"))?;
    yielder.reset();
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
    fetched_any_page: bool,
    last_page_fetch: Option<crate::time::Instant>,
}

/// Backward page source for [`page_backward_from`] so live fetching can borrow
/// `key_stream` across pages while unit tests still pass plain async closures.
trait PageFetcher {
    async fn fetch(&mut self, from: Option<String>, limit: u32) -> Option<RawPage>;
}

impl<F, Fut> PageFetcher for F
where
    F: FnMut(Option<String>, u32) -> Fut,
    Fut: std::future::Future<Output = Option<RawPage>>,
{
    async fn fetch(&mut self, from: Option<String>, limit: u32) -> Option<RawPage> {
        (self)(from, limit).await
    }
}

struct RoomPageFetcher<'a, S> {
    room: &'a Room,
    room_id: &'a RoomId,
    key_stream: Option<Pin<&'a mut S>>,
    arrived: &'a mut HashSet<String>,
    lagged: &'a mut bool,
    lag_count: &'a mut usize,
}

impl<S, E> PageFetcher for RoomPageFetcher<'_, S>
where
    S: Stream<Item = Result<Vec<RoomKeyInfo>, E>>,
{
    async fn fetch(&mut self, from: Option<String>, limit: u32) -> Option<RawPage> {
        #[cfg(test)]
        LAST_PAGES_FETCHED.fetch_add(1, Ordering::Relaxed);
        let mut options = MessagesOptions::backward();
        options.limit = UInt::from(limit);
        options.from = from;
        let page_fut = rt::timeout(PAGE_TIMEOUT, self.room.messages(options));
        let result = await_while_draining_keys(
            page_fut,
            self.key_stream.as_mut().map(Pin::as_mut),
            self.room_id,
            self.arrived,
            self.lagged,
            self.lag_count,
        )
        .await;
        if let Some(stream) = self.key_stream.as_mut() {
            let _ = drain_ready_keys(
                stream.as_mut(),
                self.room_id,
                self.arrived,
                self.lagged,
                self.lag_count,
            )
            .await;
        }
        match result {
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
    }
}

/// Pages `room.messages(MessagesOptions::backward())` back to `since` or `most`
/// displayable events, touching neither `RoomEventCache` nor `EventFocusedCache`, while
/// concurrently draining `key_stream` so the 10-slot key broadcast does not lag.
#[allow(clippy::too_many_arguments)]
async fn fetch_backward<S, E>(
    room: &Room,
    rules: &RoomVersionRules,
    most: usize,
    since: Option<u64>,
    progress: &Progress<'_>,
    yielder: &mut Yielder,
    key_stream: Option<Pin<&mut S>>,
    room_id: &RoomId,
    arrived: &mut HashSet<String>,
    lagged: &mut bool,
    lag_count: &mut usize,
) -> PagedBackward
where
    S: Stream<Item = Result<Vec<RoomKeyInfo>, E>>,
{
    let fetcher = RoomPageFetcher {
        room,
        room_id,
        key_stream,
        arrived,
        lagged,
        lag_count,
    };
    page_backward_from(
        rules,
        most,
        since,
        yielder,
        |loaded| progress.tell(loaded),
        fetcher,
    )
    .await
}

/// Pure backward paging driver (newest-first pages -> reversed to oldest-first).
///
/// Strictly trims to at most `most` newest counted events when stopping at the limit.
async fn page_backward_from(
    rules: &RoomVersionRules,
    most: usize,
    since: Option<u64>,
    yielder: &mut Yielder,
    mut on_progress: impl FnMut(usize),
    mut fetch_page: impl PageFetcher,
) -> PagedBackward {
    let mut raw: Vec<TimelineEvent> = Vec::new();
    let mut seen_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut counted_ts: Vec<Option<u64>> = Vec::new();
    let mut from: Option<String> = None;
    let mut empty_pages = 0usize;
    let mut pages_fetched = 0usize;
    let mut first_page_failed = false;
    let mut last_page_fetch: Option<crate::time::Instant> = None;

    let cut = loop {
        on_progress(counted_ts.len());
        let fetched = fetch_page.fetch(from.clone(), PAGE_LIMIT).await;
        yielder.reset();
        let Some(page) = fetched else {
            if pages_fetched == 0 {
                first_page_failed = true;
            }
            break Some(Cut::LoadFailed);
        };
        pages_fetched += 1;
        last_page_fetch = Some(crate::time::Instant::now());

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
        fetched_any_page: pages_fetched > 0,
        last_page_fetch,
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
pub(super) fn is_counted_event(ev: &TimelineEvent, rules: &RoomVersionRules) -> bool {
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
    let mut profiles = Profiles::default();
    load_profiles_into(room, items, &mut profiles, yielder).await;
    profiles.known
}

/// The room profiles looked up so far, by user, and the users who have none: for the
/// gallery's walk, which makes messages page by page and looks each sender up once.
#[derive(Default)]
pub(super) struct Profiles {
    known: HashMap<OwnedUserId, Profile>,
    unknown: HashSet<OwnedUserId>,
}

/// [`load_profiles`] into `profiles`, for the users it has not looked up yet.
async fn load_profiles_into(
    room: &Room,
    items: &[AggItem],
    profiles: &mut Profiles,
    yielder: &mut Yielder,
) {
    let mut unique: Vec<OwnedUserId> = Vec::new();
    let mut seen: HashSet<OwnedUserId> = HashSet::new();
    let mut wanted = |user: &OwnedUserId, unique: &mut Vec<OwnedUserId>| {
        if !profiles.known.contains_key(user)
            && !profiles.unknown.contains(user)
            && seen.insert(user.clone())
        {
            unique.push(user.clone());
        }
    };
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        wanted(&item.sender, &mut unique);
        if let Some(by) = &item.because.by {
            wanted(by, &mut unique);
        }
        if let Some(latest) = item
            .thread_summary
            .as_ref()
            .and_then(|t| t.latest_sender.as_ref())
        {
            wanted(latest, &mut unique);
        }
    }
    for uid in unique {
        let before = crate::time::Instant::now();
        match Profile::load(room, &uid).await {
            Some(profile) => {
                profiles.known.insert(uid, profile);
            }
            None => {
                profiles.unknown.insert(uid);
            }
        }
        if before.elapsed() >= Duration::from_millis(1) {
            yielder.reset();
        } else {
            yielder.maybe_yield().await;
        }
    }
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

/// Already-validated standalone edits for a single target event, indexed both by
/// chronological sequence (for O(log N) winning-edit lookup) and by event ID (for
/// O(1)+O(log N) redaction without linear scans).
#[derive(Default)]
struct ValidEdits {
    by_seq: BTreeMap<usize, StoredEdit>,
    seq_by_id: HashMap<OwnedEventId, usize>,
    #[cfg(test)]
    lookup_steps: usize,
}

impl ValidEdits {
    fn insert(&mut self, seq: usize, edit: StoredEdit) {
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

    fn remove_by_id(&mut self, event_id: &OwnedEventId) -> bool {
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

    fn latest(&self) -> Option<&StoredEdit> {
        self.by_seq.last_key_value().map(|(_, edit)| edit)
    }
}

/// Per-target event-ID index (`HashMap` lookup/remove without linear `Vec::retain` scans).
#[derive(Clone)]
struct TargetIndex<V> {
    map: HashMap<OwnedEventId, V>,
    #[cfg(test)]
    lookup_steps: usize,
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
    fn insert(&mut self, id: OwnedEventId, value: V) -> Option<V> {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        self.map.insert(id, value)
    }

    fn remove(&mut self, id: &OwnedEventId) -> Option<V> {
        #[cfg(test)]
        {
            self.lookup_steps += 1;
        }
        self.map.remove(id)
    }

    fn values(&self) -> impl Iterator<Item = &V> {
        self.map.values()
    }

    fn into_values(self) -> impl Iterator<Item = V> {
        self.map.into_values()
    }

    fn extend_from(&mut self, other: Self) {
        #[cfg(test)]
        {
            self.lookup_steps += other.lookup_steps;
        }
        self.map.extend(other.map);
    }
}

#[derive(Clone)]
struct StoredReaction {
    seq: usize,
    key: String,
    sender: OwnedUserId,
}

#[derive(Clone, Copy)]
enum AggRefKind {
    Edit,
    Reaction,
    PollResponse,
}

#[derive(Clone)]
struct StoredPollResponse {
    seq: usize,
    sender: OwnedUserId,
    timestamp: MilliSecondsSinceUnixEpoch,
    answers: Vec<String>,
}

#[derive(Clone)]
struct AggPoll {
    poll_start: UnstablePollStartContentBlock,
    fallback_text: Option<String>,
    responses: TargetIndex<StoredPollResponse>,
    end_time: Option<MilliSecondsSinceUnixEpoch>,
    has_been_edited: bool,
}

impl AggPoll {
    fn new(poll_start: UnstablePollStartContentBlock, fallback_text: Option<String>) -> Self {
        Self {
            poll_start,
            fallback_text,
            responses: TargetIndex::default(),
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
        /// See [`convert::leads_back`].
        continues: bool,
    },
    Call,
    UnsupportedMessage,
    UnreadableEvent,
}

impl AggKind {
    /// What is left of a change of `user_id`'s membership or profile once it is deleted: that
    /// there was one.
    fn deleted_change(user_id: OwnedUserId) -> Self {
        Self::MembershipChange {
            user_id,
            display_name: None,
            change: None,
            is_invite: false,
        }
    }
}

#[derive(Clone)]
struct AggThreadSummary {
    replies: u32,
    latest_sender: Option<OwnedUserId>,
    latest_body: Option<String>,
}

/// Active reactions on an item with O(1) lookup/insert/remove and exact
/// `IndexMap::swap_remove` key order matching `matrix-sdk-ui`'s `aggregations.rs`:
/// removing the last sender of an earlier key moves the last key into its slot.
#[derive(Default)]
struct ReactionOrder {
    entries: Vec<(String, HashSet<OwnedUserId>)>,
    index_by_key: HashMap<String, usize>,
    #[cfg(test)]
    lookup_steps: usize,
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
    /// How the edit that `kind` is taken from came: `Some(None)` for one in the clear,
    /// `None` when the message is as it was sent.
    /// Only the agent channel asks for it (`vouched`).
    edit_info: Option<Option<Arc<EncryptionInfo>>>,
    /// Active reactions in `IndexMap::swap_remove` key order with O(1) updates.
    reactions: ReactionOrder,
    /// Who deleted this event and why (from `unsigned.redacted_because` or a live
    /// `m.room.redaction` event).
    because: Because,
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
            edit_info: None,
            reactions: ReactionOrder::default(),
            because: Because::default(),
            thread_summary: None,
        }
    }

    /// What it says, if it is a message with words: what a reply to it quotes.
    fn said(&self) -> Option<&MessageType> {
        if let AggKind::Message { msgtype, .. } = &self.kind {
            Some(msgtype)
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
                | AggKind::UnableToDecrypt(_)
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
        self.reactions.add(key, sender);
    }

    fn remove_reaction(&mut self, key: &str, sender: &UserId) {
        self.reactions.remove(key, sender);
    }

    fn redact(&mut self, because: Because) {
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

struct Aggregated {
    items: Vec<AggItem>,
    index_by_id: HashMap<OwnedEventId, usize>,
    /// What there is to know of this device to say why a message cannot be read. Unless an
    /// [`InRoom`] told it, a device about which nothing is known: then only what the event
    /// itself says counts.
    device: CryptoContextInfo,
    /// Total per-target lookup/scan steps counted inside the indexed maps (`TargetIndex`,
    /// `ValidEdits`, `ReactionOrder`) during aggregation. Stays O(N) for indexed lookups and
    /// would explode to O(N^2) if any per-target `Vec::retain` / `Vec::position` scan returned.
    #[cfg(test)]
    lookup_steps: usize,
}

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

/// A device about which nothing is known: no message counts as older than it is.
fn unknown_device() -> CryptoContextInfo {
    CryptoContextInfo {
        device_creation_ts: MilliSecondsSinceUnixEpoch(UInt::from(0u32)),
        this_device_is_verified: true,
        backup_exists_on_server: true,
        is_backup_configured: true,
    }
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
    source::valid_edit(
        &orig.raw,
        orig.encryption_info.as_deref(),
        &edit.raw,
        edit.encryption_info.as_deref(),
    )
}

/// Aggregates chronological (oldest-first) `raw_events` into timeline items, applying edits
/// (validated once per edit via `source::valid_edit`), redactions (of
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
    // Pending edits whose target event has not arrived yet, keyed by edit event ID for
    // O(1) redaction; validated once when target arrives.
    let mut pending_edits: HashMap<OwnedEventId, TargetIndex<(usize, StoredEdit)>> = HashMap::new();
    // Already-validated standalone edits whose target event is in `items`, indexed by
    // chronological sequence and event ID.
    let mut valid_edits: HashMap<OwnedEventId, ValidEdits> = HashMap::new();
    // Already-validated bundled edit per target event.
    let mut valid_bundled_edits: HashMap<OwnedEventId, StoredEdit> = HashMap::new();
    // Active reaction events keyed by target event ID -> reaction event ID for O(1) redaction.
    let mut reactions_by_target: HashMap<OwnedEventId, TargetIndex<StoredReaction>> =
        HashMap::new();
    // Reference count of active reaction events per `(target_id, key, sender)` so removing
    // one duplicate reaction never scans the target's other reactions.
    let mut reaction_counts: HashMap<(OwnedEventId, String, OwnedUserId), usize> = HashMap::new();
    let mut agg_target: HashMap<OwnedEventId, (OwnedEventId, AggRefKind)> = HashMap::new();
    let mut redacted_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut redacted_because: HashMap<OwnedEventId, Because> = HashMap::new();
    let mut pending_poll_responses: HashMap<OwnedEventId, TargetIndex<StoredPollResponse>> =
        HashMap::new();
    let mut pending_poll_ends: HashMap<OwnedEventId, MilliSecondsSinceUnixEpoch> = HashMap::new();
    let mut pending_threads: HashMap<OwnedEventId, Vec<(OwnedUserId, Option<String>)>> =
        HashMap::new();
    #[cfg(test)]
    let mut retired_lookup_steps = 0usize;

    for (step, ev) in raw_events.into_iter().enumerate() {
        if step > 0 && step.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }

        let utd = match &ev.kind {
            TimelineEventKind::UnableToDecrypt { utd_info, .. } => Some(utd_info.clone()),
            TimelineEventKind::Decrypted(_) | TimelineEventKind::PlainText { .. } => None,
        };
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

        if let Some(info) = utd {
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
                AggKind::UnableToDecrypt(in_a_rooms_way(&parsed).then(|| Box::new(info))),
            );
            if redacted_ids.contains(&event_id) {
                item.redact(redacted_because.get(&event_id).cloned().unwrap_or_default());
            } else if let Some(rxns) = reactions_by_target.get(&event_id) {
                let mut ordered: Vec<&StoredReaction> = rxns.values().collect();
                ordered.sort_unstable_by_key(|r| r.seq);
                for r in ordered {
                    item.add_reaction(&r.key, &r.sender);
                }
            }
            items.push(item);
            continue;
        }

        match parsed {
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(red)) => {
                if let Some(target_id) = red.redacts(&rules.redaction).map(ToOwned::to_owned) {
                    let because = Because {
                        by: Some(sender),
                        reason: red.as_original().and_then(|red| red.content.reason.clone()),
                    };
                    redacted_ids.insert(target_id.clone());
                    redacted_because
                        .entry(target_id.clone())
                        .or_insert_with(|| because.clone());
                    if let Some((parent_id, ref_kind)) = agg_target.remove(&target_id) {
                        match ref_kind {
                            AggRefKind::Reaction => {
                                let removed_rxn = reactions_by_target
                                    .get_mut(&parent_id)
                                    .and_then(|map| map.remove(&target_id));
                                if let Some(rxn) = removed_rxn {
                                    let count_key =
                                        (parent_id.clone(), rxn.key.clone(), rxn.sender.clone());
                                    let remaining = match reaction_counts.get_mut(&count_key) {
                                        Some(c) if *c > 1 => {
                                            *c -= 1;
                                            *c
                                        }
                                        Some(_) => {
                                            reaction_counts.remove(&count_key);
                                            0
                                        }
                                        None => 0,
                                    };
                                    if remaining == 0
                                        && let Some(&parent_idx) = index_by_id.get(&parent_id)
                                    {
                                        items[parent_idx].remove_reaction(&rxn.key, &rxn.sender);
                                    }
                                }
                            }
                            AggRefKind::Edit => {
                                if let Some(pending) = pending_edits.get_mut(&parent_id) {
                                    pending.remove(&target_id);
                                }
                                let prev_latest_id = valid_edits
                                    .get(&parent_id)
                                    .and_then(ValidEdits::latest)
                                    .map(|e| e.event_id.clone());
                                let removed_valid = valid_edits
                                    .get_mut(&parent_id)
                                    .is_some_and(|e| e.remove_by_id(&target_id));
                                let removed_bundled = valid_bundled_edits
                                    .get(&parent_id)
                                    .is_some_and(|b| b.event_id == target_id);
                                if removed_bundled {
                                    valid_bundled_edits.remove(&parent_id);
                                }
                                let winner_changed = removed_bundled
                                    || (removed_valid
                                        && prev_latest_id.as_ref() == Some(&target_id));
                                if winner_changed
                                    && let Some(&parent_idx) = index_by_id.get(&parent_id)
                                {
                                    apply_winning_edit(
                                        &mut items[parent_idx],
                                        valid_edits.get(&parent_id).and_then(ValidEdits::latest),
                                        valid_bundled_edits.get(&parent_id),
                                    );
                                }
                            }
                            AggRefKind::PollResponse => {
                                if let Some(pending) = pending_poll_responses.get_mut(&parent_id) {
                                    pending.remove(&target_id);
                                }
                                if let Some(&parent_idx) = index_by_id.get(&parent_id)
                                    && let AggKind::Poll(poll) = &mut items[parent_idx].kind
                                {
                                    poll.responses.remove(&target_id);
                                }
                            }
                        }
                    } else if let Some(&idx) = index_by_id.get(&target_id) {
                        items[idx].redact(because);
                    }
                } else {
                    // Redacted redaction event: shown as redacted, matching default_event_filter.
                    let because = convert::redacted_because(&raw);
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
                    item.because = because;
                    items.push(item);
                }
            }

            AnySyncTimelineEvent::MessageLike(msg_ev) => {
                let relations = msg_ev.relations();
                let event_type = msg_ev.event_type();
                let Some(content) = msg_ev.original_content() else {
                    // Already redacted on the server: hide redacted reactions, show everything else.
                    if event_type != MessageLikeEventType::Reaction {
                        let because = convert::redacted_because(&raw);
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
                        item.because = because;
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
                            let inserted = reactions_by_target
                                .entry(target_id.clone())
                                .or_default()
                                .insert(
                                    event_id,
                                    StoredReaction {
                                        seq: step,
                                        key: key.clone(),
                                        sender: sender.clone(),
                                    },
                                )
                                .is_none();
                            if inserted {
                                *reaction_counts
                                    .entry((target_id.clone(), key.clone(), sender.clone()))
                                    .or_insert(0) += 1;
                            }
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
                                    entry.insert(step, stored);
                                    apply_winning_edit(
                                        &mut items[idx],
                                        entry.latest(),
                                        valid_bundled_edits.get(&target_id),
                                    );
                                }
                            } else {
                                agg_target.insert(
                                    event_id.clone(),
                                    (target_id.clone(), AggRefKind::Edit),
                                );
                                pending_edits
                                    .entry(target_id)
                                    .or_default()
                                    .insert(event_id, (step, stored));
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
                                    entry.insert(step, stored);
                                    apply_winning_edit(
                                        &mut items[idx],
                                        entry.latest(),
                                        valid_bundled_edits.get(&target_id),
                                    );
                                }
                            } else {
                                agg_target.insert(
                                    event_id.clone(),
                                    (target_id.clone(), AggRefKind::Edit),
                                );
                                pending_edits
                                    .entry(target_id)
                                    .or_default()
                                    .insert(event_id, (step, stored));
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
                            let resp = StoredPollResponse {
                                seq: step,
                                sender,
                                timestamp,
                                answers: c.poll_response.answers,
                            };
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if let AggKind::Poll(poll) = &mut items[idx].kind {
                                    poll.responses.insert(event_id, resp);
                                }
                            } else {
                                pending_poll_responses
                                    .entry(target_id)
                                    .or_default()
                                    .insert(event_id, resp);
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
                                mentions: msg.mentions,
                            },
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            bundled,
                            &redacted_ids,
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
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
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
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
                            poll.responses.extend_from(resps);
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
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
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
                            item.redact(
                                redacted_because.get(&event_id).cloned().unwrap_or_default(),
                            );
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
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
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
                                    let is_invite =
                                        ev.content.membership == MembershipState::Invite;
                                    let display_name = ev.content.displayname.or_else(|| {
                                        ev.unsigned.prev_content.and_then(|prev| prev.displayname)
                                    });
                                    AggKind::MembershipChange {
                                        user_id: ev.state_key,
                                        display_name,
                                        change: Some(mapped),
                                        is_invite,
                                    }
                                }
                            }
                            SyncStateEvent::Redacted(ev) => AggKind::deleted_change(ev.state_key),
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
                            item.redact(
                                redacted_because.get(&event_id).cloned().unwrap_or_default(),
                            );
                        }
                        items.push(item);
                    }

                    AnySyncStateEvent::BeaconInfo(beacon_ev) => {
                        let because = match &beacon_ev {
                            SyncStateEvent::Redacted(_) => convert::redacted_because(&raw),
                            SyncStateEvent::Original(_) => Because::default(),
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
                        item.because = because;
                        if redacted_ids.contains(&event_id) {
                            item.redact(
                                redacted_because.get(&event_id).cloned().unwrap_or_default(),
                            );
                        }
                        items.push(item);
                    }

                    other => {
                        let what = other.event_type();
                        if matches!(
                            what,
                            StateEventType::RoomName
                                | StateEventType::RoomTopic
                                | StateEventType::RoomAvatar
                                | StateEventType::RoomEncryption
                                | StateEventType::RoomCreate
                        ) {
                            let continues = matches!(
                                &other,
                                AnySyncStateEvent::RoomCreate(SyncStateEvent::Original(created))
                                    if convert::leads_back(&created.content)
                            );
                            let idx = items.len();
                            index_by_id.insert(event_id.clone(), idx);
                            let mut item = AggItem::new(
                                event_id.clone(),
                                sender,
                                timestamp,
                                raw,
                                encryption_info,
                                AggKind::OtherState { what, continues },
                            );
                            if redacted_ids.contains(&event_id) {
                                item.redact(
                                    redacted_because.get(&event_id).cloned().unwrap_or_default(),
                                );
                            }
                            items.push(item);
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    let lookup_steps = retired_lookup_steps
        + items
            .iter()
            .map(|i| i.reactions.lookup_steps)
            .sum::<usize>()
        + items
            .iter()
            .filter_map(|i| match &i.kind {
                AggKind::Poll(p) => Some(p.responses.lookup_steps),
                _ => None,
            })
            .sum::<usize>()
        + valid_edits.values().map(|v| v.lookup_steps).sum::<usize>()
        + reactions_by_target
            .values()
            .map(|v| v.lookup_steps)
            .sum::<usize>()
        + pending_edits
            .values()
            .map(|v| v.lookup_steps)
            .sum::<usize>()
        + pending_poll_responses
            .values()
            .map(|v| v.lookup_steps)
            .sum::<usize>();

    Aggregated {
        items,
        index_by_id,
        device: unknown_device(),
        #[cfg(test)]
        lookup_steps,
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_pending_on_insert(
    item: &mut AggItem,
    event_id: &OwnedEventId,
    bundled: Option<StoredEdit>,
    redacted_ids: &HashSet<OwnedEventId>,
    redacted_because: &HashMap<OwnedEventId, Because>,
    reactions_by_target: &HashMap<OwnedEventId, TargetIndex<StoredReaction>>,
    pending_edits: &mut HashMap<OwnedEventId, TargetIndex<(usize, StoredEdit)>>,
    valid_edits: &mut HashMap<OwnedEventId, ValidEdits>,
    valid_bundled_edits: &mut HashMap<OwnedEventId, StoredEdit>,
    agg_target: &mut HashMap<OwnedEventId, (OwnedEventId, AggRefKind)>,
    pending_threads: &mut HashMap<OwnedEventId, Vec<(OwnedUserId, Option<String>)>>,
    validate_edit: &mut impl FnMut(&AggItem, &StoredEdit) -> bool,
    #[cfg(test)] retired_lookup_steps: &mut usize,
    yielder: &mut Yielder,
) {
    if let Some(replies) = pending_threads.remove(event_id) {
        for (replier, body) in replies {
            item.record_thread_reply(replier, body);
        }
    }
    if redacted_ids.contains(event_id) {
        if let Some(pending) = pending_edits.remove(event_id) {
            #[cfg(test)]
            {
                *retired_lookup_steps += pending.lookup_steps;
            }
            let _ = pending;
        }
        item.redact(redacted_because.get(event_id).cloned().unwrap_or_default());
        return;
    }
    if let Some(rxns) = reactions_by_target.get(event_id) {
        let mut ordered: Vec<&StoredReaction> = rxns.values().collect();
        ordered.sort_unstable_by_key(|r| r.seq);
        for r in ordered {
            item.add_reaction(&r.key, &r.sender);
        }
    }
    if let Some(pending) = pending_edits.remove(event_id) {
        #[cfg(test)]
        {
            *retired_lookup_steps += pending.lookup_steps;
        }
        let mut ordered: Vec<(usize, StoredEdit)> = pending.into_values().collect();
        ordered.sort_unstable_by_key(|(seq, _)| *seq);
        let mut accepted = Vec::new();
        for (i, (seq, edit)) in ordered.into_iter().enumerate() {
            if i > 0 && i.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            if !redacted_ids.contains(&edit.event_id) && validate_edit(item, &edit) {
                accepted.push((seq, edit));
            }
        }
        if !accepted.is_empty() {
            let entry = valid_edits.entry(event_id.clone()).or_default();
            for (seq, edit) in accepted {
                entry.insert(seq, edit);
            }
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
    let best_standalone = valid_edits.get(event_id).and_then(ValidEdits::latest);
    let bundled = valid_bundled_edits.get(event_id);
    if best_standalone.is_some() || bundled.is_some() {
        apply_winning_edit(item, best_standalone, bundled);
    }
}

/// Applies the winning already-validated edit (if any) for `item` in O(1), reverting
/// cleanly to `unedited_kind` when all edits were redacted.
fn apply_winning_edit(
    item: &mut AggItem,
    best_standalone: Option<&StoredEdit>,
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
        item.edit_info = None;
    }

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
        (EditKind::RoomMessage(new_content), AggKind::Message { msgtype, mentions }) => {
            let mut next = new_content.msgtype.clone();
            // Edits never carry reply fallback (matches `matrix-sdk-ui` `Message::apply_edit`).
            next.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::No);
            *msgtype = next;
            mentions.clone_from(&new_content.mentions);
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
        item.edit_info = Some(edit.encryption_info.clone());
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

/// Whether `event` is encrypted the way messages in rooms are: only then the reason why it
/// cannot be read says anything.
fn in_a_rooms_way(event: &AnySyncTimelineEvent) -> bool {
    matches!(
        event,
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(
            SyncMessageLikeEvent::Original(event),
        )) if matches!(event.content.scheme, EncryptedEventScheme::MegolmV1AesSha2(_))
    )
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

/// The edit that the server sent along with an event, if it did.
pub(in crate::matrix) fn extract_bundled_edit_json(
    raw: &Raw<AnySyncTimelineEvent>,
) -> Option<Raw<AnySyncTimelineEvent>> {
    let unsigned: Raw<serde_json::Value> = raw.get_field("unsigned").ok()??;
    let relations: Raw<serde_json::Value> = unsigned.get_field("m.relations").ok()??;
    relations
        .get_field::<Raw<AnySyncTimelineEvent>>("m.replace")
        .ok()?
}

/// How that edit was encrypted; `None` if it came in the clear or cannot be read.
pub(in crate::matrix) fn bundled_edit_encryption_info(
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

/// Aggregates chronological (oldest-first) `raw` events and converts them into the
/// messages an archive would hold: edits applied, deletions honoured, ignored people
/// left out. With `room`, senders are named by their room profiles (looked up into
/// `profiles` once each); without (tests), by their user IDs. For the gallery's walk
/// (`super::gallery`), which pages as an archive does but hands over what it finds
/// page by page.
#[allow(clippy::too_many_arguments)]
pub(super) async fn messages_from(
    raw: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    room: Option<&Room>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
    profiles: &mut Profiles,
    yielder: &mut Yielder,
) -> Vec<Message> {
    let aggregated = aggregate_events(raw, rules, yielder).await;
    if let Some(room) = room {
        load_profiles_into(room, &aggregated.items, profiles, yielder).await;
    }
    build_messages(&aggregated, &profiles.known, own, ignored, now, yielder).await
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

/// A message as [`messages_from`] makes it, together with what it takes to judge whose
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

/// [`messages_from`] for the agent channel: only what are messages (not who joined or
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

// ----- Aggregated items as `Message`s: what they say goes through `convert::say` -----

async fn build_messages(
    aggregated: &Aggregated,
    profiles: &HashMap<OwnedUserId, Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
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
    now: &ZonedDateTime,
) -> Option<Message> {
    let is_own = item.sender == own;
    if !is_own && ignored.contains(&item.sender) {
        return None;
    }

    let profile = profile_details(profiles, &item.sender);
    let mut message = Message {
        id: item.event_id.to_string(),
        item: Some(ItemRef::Event(item.event_id.to_string())),
        encrypted: item.encryption_info.is_some()
            || matches!(item.kind, AggKind::UnableToDecrypt(_)),
        ..convert::begun(&item.sender, &profile, item.timestamp, is_own, now)
    };

    if item.is_msg_like() {
        message.reactions = item
            .reactions
            .entries
            .iter()
            .filter_map(|(key, senders)| convert::reaction(key, senders, own, ignored))
            .collect();

        if let Some(reply_id) = &item.in_reply_to {
            let original = aggregated
                .index_by_id
                .get(reply_id)
                .map(|&idx| &aggregated.items[idx]);
            let by = original.map(|original| profile_details(profiles, &original.sender));
            let original = original
                .zip(by.as_ref())
                .map(|(original, by)| (&*original.sender, by, original.said()));
            convert::answers(&mut message, reply_id, original, ignored);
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

    let says = match &item.kind {
        AggKind::Message { msgtype, mentions } => Says::Message {
            content: msgtype,
            mentions: mentions.as_ref(),
            edited: item.edited,
            sent: Some(&item.raw),
        },
        AggKind::Sticker(sticker) => Says::Sticker(sticker),
        AggKind::Poll(poll) => Says::Poll(poll_with_votes(poll)),
        AggKind::Redacted => Says::Deleted {
            by: Deleter::of(item.because.by.as_deref(), &item.sender, own),
            reason: item.because.reason.as_deref(),
        },
        AggKind::UnableToDecrypt(info) => Says::Locked(convert::utd_why(
            info.as_deref()
                .map(|info| UtdCause::determine(&item.raw, aggregated.device, info)),
        )),
        AggKind::MembershipChange {
            user_id,
            display_name,
            change,
            is_invite,
        } => Says::Membership {
            user: user_id,
            name: display_name.clone(),
            change: *change,
            invites: *is_invite,
        },
        AggKind::ProfileChange => Says::Profile,
        AggKind::OtherState { what, continues } => Says::State {
            what: what.clone(),
            continues: *continues,
        },
        AggKind::Call => Says::Call,
        AggKind::UnsupportedMessage => Says::Unsupported,
        AggKind::UnreadableEvent => Says::Unreadable,
    };
    convert::say(message, says, &item.sender, &profile, own, ignored)
}

/// `poll` with the votes that count.
fn poll_with_votes(poll: &AggPoll) -> convert::Poll {
    let mut ordered: Vec<&StoredPollResponse> = poll.responses.values().collect();
    ordered.sort_unstable_by_key(|r| r.seq);
    let compiled = compile_unstable_poll_results(
        &poll.poll_start,
        ordered.into_iter().map(|r| PollResponseData {
            sender: &r.sender,
            origin_server_ts: r.timestamp,
            selections: &r.answers,
        }),
        poll.end_time,
    );
    let votes = compiled
        .into_iter()
        .map(|(id, users)| {
            (
                id.to_owned(),
                users.into_iter().map(ToOwned::to_owned).collect(),
            )
        })
        .collect();
    convert::Poll {
        question: poll.poll_start.question.text.clone(),
        disclosed: matches!(poll.poll_start.kind, PollKind::Disclosed),
        max_selections: poll.poll_start.max_selections.into(),
        answers: poll
            .poll_start
            .answers
            .iter()
            .map(|a| (a.id.clone(), a.text.clone()))
            .collect(),
        votes,
        ended: poll.end_time.is_some(),
        edited: poll.has_been_edited,
        editable: false,
    }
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

#[cfg(test)]
mod tests;
