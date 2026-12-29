//! Where the events come from: page by page from the server, from the newest back to where the
//! archive begins, or what is loaded of the room here already. Also what counts as an event of the
//! archive, and when there are enough.
//!
//! Events that cannot be read yet are tried again in `late_keys.rs`.

use std::collections::HashSet;
use std::pin::Pin;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Result, anyhow};
use futures::Stream;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, RoomId, UInt};
use matrix_sdk_base::crypto::store::types::RoomKeyInfo;
use matrix_sdk_ui::timeline::default_event_filter;

use super::late_keys::{await_while_draining_keys, drain_ready_keys};
use super::{YIELD_CHECK_STRIDE, Yielder};
use crate::collect::Cut;
use crate::matrix::collect::{ARCHIVE_EVENTS, OLDEST, PAGE_TIMEOUT, Progress};
use crate::{logsafe, rt};

/// Events requested per `/messages` call.
pub(in crate::matrix::collect) const PAGE_LIMIT: u32 = 100;

/// Hard ceiling on raw events fetched per archive so a room flooded with reactions or
/// edits cannot exhaust memory or loop indefinitely.
pub(in crate::matrix::collect) const MAX_RAW_EVENTS: usize = ARCHIVE_EVENTS * 10;

/// Maximum consecutive empty `/messages` pages with changing tokens before stopping.
pub(in crate::matrix::collect) const MAX_EMPTY_PAGES: usize = 20;

#[cfg(test)]
pub(super) static LAST_PAGES_FETCHED: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(in crate::matrix::collect) fn last_pages_fetched() -> usize {
    LAST_PAGES_FETCHED.load(Ordering::Relaxed)
}

/// If the very first `/messages` page failed (offline, 5xx, 429), falls back to the room's
/// locally cached events with [`Cut::LoadFailed`]; if the cache has no displayable events
/// either, returns an error so no empty archive file is written.
pub(super) async fn resolve_fetched_or_cached<F, Fut>(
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

/// Reads the room's already-loaded events from `RoomEventCache` without contacting the
/// server and without creating a `TimelineFocus::Live` subscriber.
pub(super) async fn load_cached(
    room: &Room,
    rules: &RoomVersionRules,
    progress: &Progress<'_>,
    yielder: &mut Yielder,
) -> Result<(Vec<TimelineEvent>, Option<Cut>, usize)> {
    let Some((cache, _drops)) = crate::matrix::cache::room(room).await else {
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
pub(super) struct RawPage {
    chunk: Vec<TimelineEvent>,
    end: Option<String>,
}

/// Output of [`page_backward_from`].
pub(super) struct PagedBackward {
    events: Vec<TimelineEvent>,
    cut: Option<Cut>,
    pub(super) first_page_failed: bool,
    pub(super) fetched_any_page: bool,
    pub(super) last_page_fetch: Option<crate::time::Instant>,
}

/// Backward page source for [`page_backward_from`] so live fetching can borrow
/// `key_stream` across pages while unit tests still pass plain async closures.
pub(super) trait PageFetcher {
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
pub(super) async fn fetch_backward<S, E>(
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
pub(super) async fn page_backward_from(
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
pub(in crate::matrix::collect) fn is_counted_event(
    ev: &TimelineEvent,
    rules: &RoomVersionRules,
) -> bool {
    if ev.kind.is_utd() {
        return true;
    }
    match ev.kind.raw().deserialize() {
        Ok(event) => default_event_filter(&event, rules),
        // Failed-to-parse events become a fallback timeline item, matching Timeline.
        Err(_) => ev.event_id().is_some(),
    }
}

#[cfg(test)]
mod tests;
