//! The pinned messages of a room: pinning one and taking it back, and the list of them. An event
//! that is not loaded is asked of the server once and kept for the session ([`PinnedCache`]); the
//! saved messages of all rooms are summed up the same way ([`summarize_event`]).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedEventId};

use super::is_event_redacted;
use crate::locks::lock_or_recover;
use crate::matrix::answer::caught_within;
use crate::matrix::safety::IgnoredSet;
use crate::matrix::{manage, requests, search};
use crate::model::PinnedMessage;
use crate::rt;
use crate::text::{sanitize_line, truncate};
use crate::time::Zone;

/// Upper bound on cached remote-fetched pinned events so repeated opens avoid `/event` requests.
const PINNED_CACHE_MAX: usize = 128;

/// Cap how many pinned events are fetched in one request.
const MAX_PINNED_FETCH: usize = 50;

/// Bounded concurrency for `/event` lookups of unloaded pins.
const PINNED_CONCURRENCY: usize = 4;

const PINNED_SNIPPET_MAX: usize = 120;

/// What stands for an event that could not be loaded.
const UNAVAILABLE: &str = "[message unavailable]";

/// What stands for an event that has no text to show.
const UNSUPPORTED: &str = "[unsupported pinned item]";

/// What is kept of a pinned event. Not its sender's name: that is looked up each
/// time the list is made, so that a new name or a namesake shows (see
/// `search::member_name`).
#[derive(Clone)]
struct CachedPinned {
    sender_id: Option<String>,
    /// A date, not words: kept across days, and named on the day it is shown.
    date: Option<jiff::civil::Date>,
    time: String,
    snippet: String,
    redacted: bool,
    undecryptable: bool,
    /// An event of a kind that has no text; `snippet` says so in the pinned
    /// list's words.
    no_text: bool,
}

/// Bounded FIFO cache for pinned events loaded via `/event`.
#[derive(Default)]
pub(in crate::matrix) struct PinnedCache {
    entries: HashMap<(String, String), CachedPinned>,
    order: VecDeque<(String, String)>,
}

impl PinnedCache {
    fn get(&self, room_id: &str, event_id: &str) -> Option<&CachedPinned> {
        self.entries.get(&(room_id.to_owned(), event_id.to_owned()))
    }

    fn insert(&mut self, room_id: String, event_id: String, entry: CachedPinned) {
        let key = (room_id, event_id);
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = entry;
            return;
        }
        if self.order.len() >= PINNED_CACHE_MAX
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    pub(in crate::matrix) fn invalidate_room_event(&mut self, room_id: &str, event_id: &str) {
        let key = (room_id.to_owned(), event_id.to_owned());
        // Its place in the order goes too. Left behind, it would take up room as if it
        // were an entry, and once at the front it would put out the entry the event
        // got when it was looked up again, long before that one's turn.
        if self.entries.remove(&key).is_some() {
            self.order.retain(|kept| *kept != key);
        }
    }
}

pub(in crate::matrix) async fn pin(
    room: &Room,
    event_id: &str,
    pinned: bool,
    cache: &Arc<Mutex<PinnedCache>>,
) -> Result<Vec<String>, String> {
    let eid = EventId::parse(event_id).map_err(|_| "That is not a valid message ID.".to_owned())?;
    if pinned {
        let (what, done) = ("pin that message", "the message was pinned");
        manage::changed(manage::STEPS, what, done, room.pin_event(&eid)).await?;
    } else {
        let (what, done) = ("unpin that message", "the message was unpinned");
        manage::changed(manage::STEPS, what, done, room.unpin_event(&eid)).await?;
    }
    lock_or_recover(cache).invalidate_room_event(room.room_id().as_str(), event_id);
    let existing = match room.pinned_event_ids() {
        Some(ids) => ids,
        // (What the change makes of the list is worked out below, also without it.)
        None => {
            let loading = async { room.load_pinned_events().await.ok().flatten() };
            caught_within("moderation::pinned_now", requests::STEP, |_| None, loading)
                .await
                .unwrap_or_default()
        }
    };
    let mut ids: Vec<String> = existing.into_iter().map(|id| id.to_string()).collect();
    if pinned {
        if !ids.iter().any(|id| id == event_id) {
            ids.push(event_id.to_owned());
        }
    } else {
        ids.retain(|id| id != event_id);
    }
    Ok(ids)
}

/// The newest of the room's pinned messages. The server gets `within` for the list of them, and
/// for each message that is not known here.
pub(in crate::matrix) async fn fetch_pinned(
    room: &Room,
    cache: &Arc<Mutex<PinnedCache>>,
    ignored: &IgnoredSet,
    within: Duration,
) -> (Vec<PinnedMessage>, Option<String>) {
    const WHAT: &str = "load pinned messages";
    let ids = match room.pinned_event_ids() {
        Some(ids) => ids,
        None => match rt::timeout(within, room.load_pinned_events()).await {
            Ok(Ok(ids)) => ids.unwrap_or_default(),
            Ok(Err(err)) => {
                let failed = manage::failed(WHAT, &err).could_not();
                return (Vec::new(), Some(failed));
            }
            Err(_) => return (Vec::new(), Some(requests::late(WHAT))),
        },
    };
    let room_id = room.room_id().to_string();
    let own_user = room.own_user_id().as_str().to_owned();
    let total = ids.len();
    // Show newest pinned events first while keeping fetch cost bounded.
    let wanted: Vec<OwnedEventId> = ids.into_iter().rev().take(MAX_PINNED_FETCH).collect();
    let loaded = futures::stream::iter(wanted)
        .map(|eid| {
            let room = room.clone();
            let room_id = room_id.clone();
            let cache = cache.clone();
            async move { load_one_pinned(&room, &room_id, &eid, &cache, within).await }
        })
        .buffered(PINNED_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    // Each sender's name as the member list has it now, looked up once.
    let mut names: HashMap<String, String> = HashMap::new();
    for (_, cached) in &loaded {
        if let Some(uid) = &cached.sender_id
            && !names.contains_key(uid)
        {
            names.insert(uid.clone(), sender_name(room, uid).await);
        }
    }
    let results: Vec<PinnedMessage> = loaded
        .into_iter()
        .map(|(eid, cached)| {
            let sender = cached
                .sender_id
                .as_ref()
                .and_then(|uid| names.get(uid).cloned())
                .unwrap_or_default();
            let is_ignored = cached
                .sender_id
                .as_deref()
                .is_some_and(|uid| uid != own_user && ignored.contains(uid));
            if is_ignored {
                PinnedMessage {
                    event_id: eid,
                    sender: "Ignored user".to_owned(),
                    sender_id: None,
                    day: String::new(),
                    date: cached.date,
                    time: cached.time,
                    snippet: "Message from an ignored user".to_owned(),
                    redacted: false,
                    undecryptable: false,
                    ignored: true,
                }
            } else {
                PinnedMessage {
                    event_id: eid,
                    sender,
                    sender_id: cached.sender_id,
                    day: String::new(),
                    date: cached.date,
                    time: cached.time,
                    snippet: cached.snippet,
                    redacted: cached.redacted,
                    undecryptable: cached.undecryptable,
                    ignored: false,
                }
            }
        })
        .collect();
    let note = (total > MAX_PINNED_FETCH)
        .then(|| format!("Showing newest {MAX_PINNED_FETCH} of {total} pinned messages."));
    (results, note)
}

/// What an event is, for the saved messages list.
pub(in crate::matrix) enum EventSummary {
    Found {
        sender: String,
        sender_id: Option<String>,
        kind: SummaryKind,
    },
    /// It could not be loaded (or its id is none).
    Unavailable,
}

pub(in crate::matrix) enum SummaryKind {
    /// Its text, one line, cut as the pinned list cuts it.
    Text(String),
    /// A kind of event that has no text to show.
    NoText,
    Redacted,
    Undecryptable,
}

/// One event summarised as the pinned list would show it.
pub(in crate::matrix) async fn summarize_event(
    room: &Room,
    event_id: &str,
    cache: &Arc<Mutex<PinnedCache>>,
) -> EventSummary {
    let Ok(eid) = EventId::parse(event_id) else {
        return EventSummary::Unavailable;
    };
    let Some(found) = load_event(room, room.room_id().as_str(), &eid, cache).await else {
        return EventSummary::Unavailable;
    };
    let sender = match &found.sender_id {
        Some(uid) => sender_name(room, uid).await,
        None => String::new(),
    };
    EventSummary::Found {
        sender,
        sender_id: found.sender_id,
        kind: if found.redacted {
            SummaryKind::Redacted
        } else if found.undecryptable {
            SummaryKind::Undecryptable
        } else if found.no_text {
            SummaryKind::NoText
        } else {
            SummaryKind::Text(found.snippet)
        },
    }
}

/// One pinned event; what could not be loaded gets a line that says so.
async fn load_one_pinned(
    room: &Room,
    room_id: &str,
    eid: &EventId,
    cache: &Arc<Mutex<PinnedCache>>,
    within: Duration,
) -> (String, CachedPinned) {
    let found = rt::timeout(within, load_event(room, room_id, eid, cache)).await;
    let found = found.ok().flatten().unwrap_or_else(|| CachedPinned {
        sender_id: None,
        date: None,
        time: String::new(),
        snippet: UNAVAILABLE.to_owned(),
        redacted: false,
        undecryptable: false,
        no_text: false,
    });
    (eid.to_string(), found)
}

/// Loads one event: from the event cache, else from what was loaded before, else
/// from the server. `None` if it is not to be had.
async fn load_event(
    room: &Room,
    room_id: &str,
    eid: &EventId,
    cache: &Arc<Mutex<PinnedCache>>,
) -> Option<CachedPinned> {
    let eid_str = eid.to_string();
    // Local EventCache reflects redactions and edits without network traffic.
    if let Some((event_cache, _drops)) = crate::matrix::cache::room(room).await
        && let Ok(Some((ev, mut edits))) = event_cache
            .find_event_with_relations(eid, Some(vec![RelationType::Replacement]))
            .await
    {
        let ev = search::heal_utd_event(room, &event_cache, ev).await;
        for edit in &mut edits {
            if edit.kind.is_utd() {
                *edit = search::heal_utd_event(room, &event_cache, edit.clone()).await;
            }
        }
        let parsed = build_cached_pinned(&ev, &edits);
        if !parsed.undecryptable {
            lock_or_recover(cache).insert(room_id.to_owned(), eid_str, parsed.clone());
        }
        return Some(parsed);
    }

    if let Some(hit) = lock_or_recover(cache).get(room_id, &eid_str).cloned() {
        return Some(hit);
    }

    let ev = room.load_or_fetch_event(eid, None).await.ok()?;
    let parsed = build_cached_pinned(&ev, &[]);
    if !parsed.undecryptable {
        lock_or_recover(cache).insert(room_id.to_owned(), eid_str, parsed.clone());
    }
    Some(parsed)
}

fn build_cached_pinned(event: &TimelineEvent, relations: &[TimelineEvent]) -> CachedPinned {
    let (date, time) = event.timestamp.map(date_and_time).unwrap_or_default();
    let sender_id = event.sender().map(|u| u.as_str().to_owned());

    if event.kind.is_utd() {
        return CachedPinned {
            sender_id,
            date,
            time,
            snippet: "Encrypted message (key unavailable)".to_owned(),
            redacted: false,
            undecryptable: true,
            no_text: false,
        };
    }

    if is_event_redacted(event) {
        return CachedPinned {
            sender_id,
            date,
            time,
            snippet: "[message deleted]".to_owned(),
            redacted: true,
            undecryptable: false,
            no_text: false,
        };
    }

    let text = search::extract_event_text(event, relations);
    let no_text = text.is_none();
    let snippet = match text {
        Some(text) => {
            let clean = sanitize_line(&text);
            if clean.is_empty() {
                "[message]".to_owned()
            } else {
                truncate(clean.trim(), PINNED_SNIPPET_MAX)
            }
        }
        None => UNSUPPORTED.to_owned(),
    };

    CachedPinned {
        sender_id,
        date,
        time,
        snippet,
        redacted: false,
        undecryptable: false,
        no_text,
    }
}

/// The day `ts` fell on and its time of day ("14:05"), in the user's zone.
fn date_and_time(ts: MilliSecondsSinceUnixEpoch) -> (Option<jiff::civil::Date>, String) {
    match Zone::Local.at_millis(u64::from(ts.get())) {
        Some(when) => (Some(when.date()), when.strftime("%H:%M").to_string()),
        None => (None, String::new()),
    }
}

/// The name of the user `uid` as the member list has it now (see
/// `search::member_name`); the ID's first part if it is not a user ID.
async fn sender_name(room: &Room, uid: &str) -> String {
    match matrix_sdk::ruma::UserId::parse(uid) {
        Ok(user) => search::member_name(room, &user).await,
        Err(_) => crate::text::sanitize_line(uid),
    }
}

#[cfg(test)]
mod tests;
