//! Room archiving without touching the room's live timeline or event-focused cache
//! (`RoomEventCache::events()` for `Span::Loaded`, and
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
//! `scheduler.yield()`) whenever `YIELD_INTERVAL` (~30 ms) has elapsed since the previous
//! yield or awaited fetch across paging, UTD decryption retries, deduplication,
//! aggregation, profile/member loading, message conversion, and writing so queued timers,
//! sync fetches, progress paints, and `Esc` cancellation stay responsive without hidden-tab
//! throttling stalls.
//!
//! In here is the way of an archive from the first page to the written file
//! ([`archive_with_name_at`]), and what gives the page its turns ([`Yielder`]). Each step has a
//! file; the gallery and the agents' older messages use some of them, too:
//!
//! | File | Holds |
//! |---|---|
//! | `pages.rs` | the events of the room, from the server or from the cache here |
//! | `late_keys.rs` | waiting for the keys of what cannot be read yet, and trying once more |
//! | `aggregate.rs` | the events put together: edits, deletions, reactions, polls, threads |
//! | `items.rs` | what is collected of each event while that goes on |
//! | `bundled.rs` | what an event says of others, and what the server sent along with it |
//! | `messages.rs` | what came of it as the app's own [`Message`]s |
//! | `vouched.rs` | the same for agents: with how each message was encrypted |
//!
//! How the file looks (Markdown) is in `archive.rs` at the root of the engine, writing it out in
//! `collect.rs`, where the commands come in, too.

// Text here comes from others: it is cut with `get`, `split_once` and the like, which
// cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

mod aggregate;
mod bundled;
mod items;
mod late_keys;
mod messages;
mod pages;
#[cfg(not(target_family = "wasm"))]
mod vouched;

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(target_family = "wasm")]
use std::time::Duration;

use aggregate::aggregate_events;
use anyhow::{Result, anyhow};
use jiff::ZonedDateTime;
use late_keys::retry_utd_events;
use matrix_sdk::Room;
use messages::{build_messages, load_profiles};
#[cfg(test)]
use pages::LAST_PAGES_FETCHED;
use pages::{fetch_backward, load_cached, resolve_fetched_or_cached};
use tokio::sync::watch;

use super::super::safety::IgnoredSet;
use super::{ARCHIVE_EVENTS, ArchiveTarget, Archived, Progress, StopOnDrop, member_names_yielding};
use crate::archive::Stamp;
use crate::collect::{Cut, Span};
use crate::model::Message;
#[cfg(target_family = "wasm")]
use crate::rt;

pub(in crate::matrix) use bundled::{bundled_edit_encryption_info, extract_bundled_edit_json};
pub(super) use late_keys::decrypt_utd_indices;
#[cfg(test)]
pub(super) use late_keys::{
    UtdDecrypter, decrypt_utd_indices_with, forget_waited_for_keys, last_key_stream_lags,
    last_utd_after_paging, last_utd_retry_attempts, last_waited_for_keys, retry_loaded_utds,
};
pub(super) use messages::{Profiles, messages_from};
#[cfg(test)]
pub(super) use pages::last_pages_fetched;
pub(super) use pages::{MAX_EMPTY_PAGES, MAX_RAW_EVENTS, PAGE_LIMIT, is_counted_event};
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) use vouched::{InRoom, Said, Vouched, vouched};

/// Elapsed wall time between browser event-loop yields on `wasm32`.
#[cfg(target_family = "wasm")]
const YIELD_INTERVAL: Duration = Duration::from_millis(30);
/// Tight-loop iteration stride between elapsed-time yield checks.
pub(super) const YIELD_CHECK_STRIDE: usize = 64;

/// Elapsed-time yield helper for `wasm32` (no-op on native).
///
/// Yields via [`rt::yield_turn`](crate::rt::yield_turn) (`MessageChannel`) only when
/// `YIELD_INTERVAL` (~30 ms) of synchronous work has passed since the last yield or awaited fetch.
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

    /// Yields to the browser event loop on `wasm32` if `YIELD_INTERVAL` has elapsed.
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
    // was fetched (`Span::Loaded`, or the cache because the first page failed), do one local
    // yielding decrypt pass over cached UTDs without waiting.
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

#[cfg(test)]
mod tests;
