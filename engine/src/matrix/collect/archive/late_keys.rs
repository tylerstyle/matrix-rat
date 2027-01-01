//! Events that could not be decrypted as they came. Their keys may arrive while the pages do, or
//! shortly after (from the key backup, or from another device): they are listened for, waited for a
//! few seconds, and what has its key by then is decrypted. One event of each session is tried before
//! the others of it, for a room can hold thousands that nobody has a key for.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use futures::{Stream, StreamExt};
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::{TimelineEvent, TimelineEventKind};
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk_base::crypto::store::types::RoomKeyInfo;

use super::{YIELD_CHECK_STRIDE, Yielder};
use crate::rt;

/// Maximum total time to wait after paging for per-session key backup downloads.
const BACKUP_RETRY_BUDGET: Duration = Duration::from_secs(5);

/// Stop waiting early if no needed room key arrives within this idle window.
const BACKUP_IDLE_TIMEOUT: Duration = Duration::from_secs(1);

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
pub(in crate::matrix::collect) fn last_utd_retry_attempts() -> usize {
    LAST_UTD_RETRY_ATTEMPTS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(in crate::matrix::collect) fn last_key_stream_lags() -> usize {
    LAST_KEY_STREAM_LAGS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(in crate::matrix::collect) fn last_utd_after_paging() -> usize {
    LAST_UTD_AFTER_PAGING.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(in crate::matrix::collect) fn last_waited_for_keys() -> bool {
    LAST_WAITED_FOR_KEYS.load(Ordering::Relaxed)
}

/// For a test that goes by [`last_waited_for_keys`] while its archive is still at work: an
/// archive only begins it anew after its paging.
#[cfg(test)]
pub(in crate::matrix::collect) fn forget_waited_for_keys() {
    LAST_WAITED_FOR_KEYS.store(false, Ordering::Relaxed);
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

pub(super) async fn drain_ready_keys<S, E>(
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
pub(super) async fn await_while_draining_keys<Fut, S, E>(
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
/// key backups are enabled after paging. When no page was fetched (`Span::Loaded`, or the
/// cache because the first page failed), runs one bounded yielding decrypt pass over cached
/// UTDs without waiting so events whose keys are already in the crypto store still decrypt
/// cleanly.
#[allow(clippy::too_many_arguments)]
pub(super) async fn retry_utd_events<S, E>(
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

    // `Span::Loaded` and the fallback to the cache never contact `/messages` and never wait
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

/// The one pass over what is loaded (as for [`crate::collect::Span::Loaded`]: no page was
/// fetched), over events the test keeps itself.
#[cfg(test)]
pub(in crate::matrix::collect) async fn retry_loaded_utds(
    room: &Room,
    events: &mut [TimelineEvent],
) {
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

pub(in crate::matrix::collect) trait UtdDecrypter {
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

pub(in crate::matrix::collect) async fn decrypt_utd_indices(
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
/// O(sessions) when keys are missing, across every retry pass (cached events, lag, post-wait).
pub(in crate::matrix::collect) async fn decrypt_utd_indices_with<D: UtdDecrypter>(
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

#[cfg(test)]
mod tests;
