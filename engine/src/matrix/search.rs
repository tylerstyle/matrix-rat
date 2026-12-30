//! Global full-text search over locally indexed messages across joined rooms.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

#[cfg(not(target_family = "wasm"))]
use futures::StreamExt;
#[cfg(any(not(target_family = "wasm"), test))]
use jiff::ZonedDateTime;
#[cfg(any(not(target_family = "wasm"), test))]
use matrix_sdk::RoomState;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCache;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, SyncRoomMessageEvent};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId,
};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::event_cache::store::EventCacheStoreLockState;
use tokio::sync::watch;
use unicode_segmentation::UnicodeSegmentation;

use super::MatrixEvent;
use super::answer;
use super::collect::{bundled_edit_encryption_info, extract_bundled_edit_json};
#[cfg(any(not(target_family = "wasm"), test))]
use super::convert;
use super::left::LeftRooms;
use super::safety::IgnoredSet;
#[cfg(any(not(target_family = "wasm"), test))]
use super::safety::is_ignored_in;
use super::source::valid_edit;
use crate::rt::{self, JoinHandle};

#[cfg(any(not(target_family = "wasm"), test))]
const SEARCH_BATCH_SIZE: usize = 16;
#[cfg(any(not(target_family = "wasm"), test))]
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_SNIPPET_CHARS: usize = 400;

#[derive(Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub room_id: String,
    pub event_id: String,
    pub thread_root: Option<String>,
    pub room_name: String,
    pub sender: String,
    pub date: String,
    pub snippet: String,
}

/// Never logs ids, room names, sender display names, or message snippets.
impl fmt::Debug for SearchHit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SearchHit(thread: {})", self.thread_root.is_some())
    }
}

/// Removes persisted per-room search index directories whose room IDs are no longer
/// joined. Called when no `RoomIndex` handles are open (startup before sync/search, and
/// session shutdown after dropping the `Client`) because matrix-sdk 0.21.0 keeps an
/// in-memory `HashMap<OwnedRoomId, RoomIndex>` without a public way to remove one room
/// (its `SearchIndex::clear` removes them all).
#[cfg(not(target_family = "wasm"))]
fn prune_search_dir(search_dir: &Path, joined_room_ids: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(search_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if RoomId::parse(&name).is_ok()
            && !joined_room_ids.contains(&name)
            && let Err(err) = std::fs::remove_dir_all(entry.path())
        {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not prune stale search index");
        }
    }
}

/// Returns the IDs of every currently joined room. Not those left in this session,
/// which can look joined while they are not (see `super::left`): their index goes too.
pub(super) fn joined_room_ids(client: &Client, left: &LeftRooms) -> HashSet<String> {
    client
        .joined_rooms()
        .into_iter()
        .filter(|room| !left.gone(room))
        .map(|room| room.room_id().to_string())
        .collect()
}

/// Prunes non-joined room search index directories using the client's restored room list.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn prune_stale_search_indexes(client: &Client, search_dir: &Path) {
    // Before the session: nothing was left in it yet.
    let joined = joined_room_ids(client, &LeftRooms::default());
    prune_search_dir_off_loop(search_dir, joined).await;
}

/// [`prune_search_dir`] on the blocking threads: an index is a folder of many files,
/// and the worker's loop must not stop for them.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn prune_search_dir_off_loop(search_dir: &Path, joined: HashSet<String>) {
    let search_dir = search_dir.to_owned();
    let _ = tokio::task::spawn_blocking(move || prune_search_dir(&search_dir, &joined)).await;
}

/// The browser keeps no index (no `experimental-search`): there is nothing to prune.
#[cfg(target_family = "wasm")]
pub(crate) async fn prune_search_dir_off_loop(_search_dir: &Path, _joined: HashSet<String>) {}

pub(super) struct Searcher {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
    task: Option<JoinHandle<()>>,
}

impl Searcher {
    pub(super) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: LeftRooms,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            left,
            task: None,
        }
    }

    pub(super) fn start(&mut self, generation: u64, query: String) {
        self.cancel();
        let client = self.client.clone();
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let left = self.left.clone();
        self.task = Some(rt::spawn(searching(
            generation,
            events.clone(),
            async move {
                run_search(client, events, ignored, &left, generation, query).await;
            },
        )));
    }

    pub(super) fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Does `work`, the search `generation`, which tells what it finds and then that it is done;
/// that is told with a note if it panics.
fn searching(
    generation: u64,
    events: crate::matrix::MatrixEventTx,
    work: impl Future<Output = ()>,
) -> impl Future<Output = ()> {
    let stopped = MatrixEvent::SearchResults {
        generation,
        hits: Vec::new(),
        done: true,
        note: Some("Search stopped unexpectedly.".to_owned()),
    };
    answer::watch("search::global", events, stopped, work)
}

impl Drop for Searcher {
    fn drop(&mut self) {
        self.cancel();
    }
}

async fn store_missing_or_utd(room_cache: &RoomEventCache, event: &TimelineEvent) -> bool {
    let Some(event_id) = event.event_id() else {
        return false;
    };
    !matches!(
        room_cache
            .find_event_with_relations(event_id, Some(vec![RelationType::Replacement]))
            .await,
        Ok(Some((stored, _))) if !stored.kind.is_utd()
    )
}

async fn ensure_decrypted_in_store(
    client: &Client,
    room_id: &RoomId,
    room_cache: &RoomEventCache,
    event: &TimelineEvent,
) {
    if event.kind.is_utd() || !store_missing_or_utd(room_cache, event).await {
        return;
    }
    if let Ok(lock_state) = client.event_cache_store().lock().await {
        let (EventCacheStoreLockState::Clean(store) | EventCacheStoreLockState::Dirty(store)) =
            lock_state;
        let _ = store.save_event(room_id, event.clone()).await;
    }
}

async fn try_decrypt_utd(room: &Room, event: &TimelineEvent) -> Option<TimelineEvent> {
    if !event.kind.is_utd() {
        return None;
    }
    let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(enc))) =
        event.raw().deserialize()
    else {
        return None;
    };
    enc.as_original()?;
    let decrypted = room
        .decrypt_event(
            event
                .raw()
                .cast_ref_unchecked::<OriginalSyncRoomEncryptedEvent>(),
            None,
        )
        .await
        .ok()?;
    (!decrypted.kind.is_utd()).then_some(decrypted)
}

#[cfg(not(target_family = "wasm"))]
async fn run_search(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: &LeftRooms,
    generation: u64,
    query: String,
) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        let _ = events.send(MatrixEvent::SearchResults {
            generation,
            hits: Vec::new(),
            done: true,
            note: None,
        });
        return;
    }

    let now = crate::time::Zone::Local.now();
    let mut room_names = HashMap::new();
    let mut sender_names = HashMap::new();
    let mut seen: HashSet<(OwnedRoomId, String)> = HashSet::new();
    let mut batch = Vec::with_capacity(SEARCH_BATCH_SIZE);
    let mut emitted_any = false;
    let mut resolved_count = 0usize;
    let mut active_query = trimmed.to_owned();
    let builder = client.search_messages(active_query.clone());
    let mut stream = Box::pin(builder.build());
    let mut note = None;

    'outer: while let Some(page) = stream.next().await {
        let entries = match page {
            Ok(entries) => entries,
            Err(err) => {
                // Retry once with operator punctuation stripped if an incomplete syntax
                // token (unmatched quote/paren, URL scheme colon) failed parsing.
                if !emitted_any && batch.is_empty() && active_query == trimmed {
                    let fallback = sanitize_query(trimmed);
                    if !fallback.is_empty() && fallback != trimmed {
                        active_query = fallback;
                        stream = Box::pin(client.search_messages(active_query.clone()).build());
                        continue;
                    }
                    if fallback.is_empty() {
                        break;
                    }
                }
                tracing::debug!(why = %crate::logsafe::kind(&err), generation, "global message search failed");
                note = Some("Could not search that query".to_owned());
                break;
            }
        };

        for (room_id, _timestamp, event_id) in entries {
            let Some(hit) = resolve_hit(
                &client,
                &ignored,
                left,
                &room_id,
                &event_id,
                &active_query,
                &now,
                &mut room_names,
                &mut sender_names,
            )
            .await
            else {
                continue;
            };
            if !seen.insert((room_id, hit.event_id.clone())) {
                continue;
            }

            if resolved_count >= MAX_SEARCH_RESULTS {
                note = Some(format!(
                    "Showing the newest {MAX_SEARCH_RESULTS} matches — refine your search"
                ));
                break 'outer;
            }

            resolved_count += 1;
            batch.push(hit);
            if batch.len() >= SEARCH_BATCH_SIZE {
                emitted_any = true;
                let _ = events.send(MatrixEvent::SearchResults {
                    generation,
                    hits: std::mem::take(&mut batch),
                    done: false,
                    note: None,
                });
            }
        }
    }

    let _ = events.send(MatrixEvent::SearchResults {
        generation,
        hits: batch,
        done: true,
        note,
    });
}

/// The browser has no local index (no `experimental-search`): a search ends at once,
/// with nothing found and a note that says why.
#[cfg(target_family = "wasm")]
async fn run_search(
    _client: Client,
    events: crate::matrix::MatrixEventTx,
    _ignored: watch::Receiver<IgnoredSet>,
    _left: &LeftRooms,
    generation: u64,
    _query: String,
) {
    let _ = events.send(MatrixEvent::SearchResults {
        generation,
        hits: Vec::new(),
        done: true,
        note: Some("Searching messages is not available in the browser".to_owned()),
    });
}

#[allow(clippy::too_many_arguments)]
#[cfg(any(not(target_family = "wasm"), test))]
async fn resolve_hit(
    client: &Client,
    ignored: &watch::Receiver<IgnoredSet>,
    left: &LeftRooms,
    room_id: &OwnedRoomId,
    event_id: &EventId,
    query: &str,
    now: &ZonedDateTime,
    room_names: &mut HashMap<OwnedRoomId, String>,
    sender_names: &mut HashMap<(OwnedRoomId, OwnedUserId), String>,
) -> Option<SearchHit> {
    let room = client.get_room(room_id)?;
    // Not from a room left here, which can look joined while it is not (see
    // `super::left`): its messages are kept in the index until the session ends.
    if room.state() != RoomState::Joined || left.gone(&room) {
        return None;
    }

    let (mut event, mut relations) = load_event_with_replacements(&room, event_id).await?;
    if event
        .sender()
        .is_some_and(|sender| is_ignored_in(ignored, &sender))
    {
        return None;
    }
    let mut resolved_event_id = event_id.to_owned();
    // When a message has been edited, the search index returns the edit event's ID as
    // primary key. Unwrap to the original target event so SearchHit carries its
    // canonical ItemRef event ID, thread root relation, timestamp, and validated text.
    if let Some(target_id) = replacement_target(&event)
        && target_id != resolved_event_id
        && let Some((orig_event, orig_relations)) =
            load_event_with_replacements(&room, &target_id).await
    {
        event = orig_event;
        relations = orig_relations;
        resolved_event_id = target_id;
    }

    let sender_id = event.sender()?;
    if is_ignored_in(ignored, &sender_id) {
        return None;
    }

    let body = extract_event_text(&event, &relations)?;
    let snippet = window_snippet(&body, query);
    if snippet.is_empty() {
        return None;
    }
    let thread_root = extract_thread_root(&event);

    let room_name = cached_room_name(&room, room_names).await;
    let sender = cached_sender_name(&room, &sender_id, sender_names).await;
    let date = event
        .timestamp()
        .and_then(convert::local_time)
        .map(|when| convert::day_label(&when, now))
        .unwrap_or_default();

    Some(SearchHit {
        room_id: room_id.to_string(),
        event_id: resolved_event_id.to_string(),
        thread_root,
        room_name,
        sender,
        date,
        snippet,
    })
}

/// The message that `event` is an edit of; `None` if it is none.
pub(super) fn replacement_target(event: &TimelineEvent) -> Option<OwnedEventId> {
    Some(replacement(event.raw())?.of)
}

#[cfg(any(not(target_family = "wasm"), test))]
fn extract_thread_root(event: &TimelineEvent) -> Option<String> {
    let Ok(AnySyncTimelineEvent::MessageLike(msg)) = event.raw().deserialize() else {
        return None;
    };
    if let AnySyncMessageLikeEvent::RoomMessage(room_msg) = msg {
        let orig = room_msg.as_original()?;
        return match &orig.content.relates_to {
            Some(Relation::Thread(thread)) => Some(thread.event_id.to_string()),
            _ => None,
        };
    }
    thread_root_from_raw(event.raw().json().get())
}

#[cfg(any(not(target_family = "wasm"), test))]
fn thread_root_from_raw(raw_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    let rel = value.get("content")?.get("m.relates_to")?;
    if rel.get("rel_type")?.as_str()? != "m.thread" {
        return None;
    }
    let id = rel.get("event_id")?.as_str()?;
    EventId::parse(id).ok().map(|ev| ev.to_string())
}

pub(super) async fn heal_utd_event(
    room: &Room,
    cache: &RoomEventCache,
    mut event: TimelineEvent,
) -> TimelineEvent {
    if !event.kind.is_utd() {
        return event;
    }
    if let Some(id) = event.event_id()
        && let Ok(Some(cached)) = cache.find_event(id).await
        && !cached.kind.is_utd()
    {
        event = cached;
    } else if let Some(decrypted) = try_decrypt_utd(room, &event).await {
        event = decrypted;
    }
    if !event.kind.is_utd() {
        let client = room.client();
        ensure_decrypted_in_store(&client, room.room_id(), cache, &event).await;
    }
    event
}

pub(super) async fn load_event_with_replacements(
    room: &Room,
    event_id: &EventId,
) -> Option<(TimelineEvent, Vec<TimelineEvent>)> {
    if let Some((cache, _drops)) = super::cache::room(room).await
        && let Ok(Some((event, mut edits))) = cache
            .find_event_with_relations(event_id, Some(vec![RelationType::Replacement]))
            .await
    {
        let event = heal_utd_event(room, &cache, event).await;
        for edit in &mut edits {
            if edit.kind.is_utd() {
                let replacement = heal_utd_event(room, &cache, edit.clone()).await;
                *edit = replacement;
            }
        }
        return Some((event, edits));
    }

    room.load_or_fetch_event(event_id, None)
        .await
        .ok()
        .map(|event| (event, Vec::new()))
}

pub(super) fn extract_event_text(
    event: &TimelineEvent,
    relations: &[TimelineEvent],
) -> Option<String> {
    let Ok(AnySyncTimelineEvent::MessageLike(msg)) = event.raw().deserialize() else {
        return None;
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma AnySyncMessageLikeEvent"
    )]
    match msg {
        AnySyncMessageLikeEvent::RoomMessage(msg) => {
            let orig = msg.as_original()?;
            // The current text: of the newest edit that counts in the event cache, else of
            // the one in the event's bundled relations.
            let replaced =
                latest_replacement(event, relations).or_else(|| bundled_replacement(event));
            let msgtype = replaced.as_ref().unwrap_or(&orig.content.msgtype);
            Some(msgtype.body().to_owned())
        }
        AnySyncMessageLikeEvent::Sticker(sticker) => {
            Some(sticker.as_original()?.content.body.clone())
        }
        AnySyncMessageLikeEvent::PollStart(poll) => poll
            .as_original()?
            .content
            .poll
            .question
            .text
            .find_plain()
            .map(str::to_owned),
        AnySyncMessageLikeEvent::UnstablePollStart(poll) => Some(
            poll.as_original()?
                .content
                .poll_start()
                .question
                .text
                .clone(),
        ),
        _ => None,
    }
}

/// The edit among `relations` that `original` (a text message or a file) shows: the newest
/// one that counts (see [`super::source::valid_edit`]). One that does not count hides no
/// other, and of two from the same moment the later in the list is taken, as in the
/// timeline.
pub(super) fn latest_edit<'a>(
    original: &TimelineEvent,
    relations: &'a [TimelineEvent],
) -> Option<&'a TimelineEvent> {
    relations
        .iter()
        .filter(|edit| {
            valid_edit(
                original.raw(),
                original.encryption_info().map(|info| &**info),
                edit.raw(),
                edit.encryption_info().map(|info| &**info),
            )
        })
        .filter_map(|edit| Some((replacement(edit.raw())?.sent, edit)))
        // (Of equal ones the last.)
        .max_by_key(|(sent, _)| *sent)
        .map(|(_, edit)| edit)
}

/// What `original` says by the [`latest_edit`] of `relations`.
pub(super) fn latest_replacement(
    original: &TimelineEvent,
    relations: &[TimelineEvent],
) -> Option<MessageType> {
    let edit = latest_edit(original, relations)?;
    Some(replacement(edit.raw())?.says)
}

/// What `original` says by the edit the server sent along with it, if that one counts. How
/// it was encrypted is known only for one the SDK decrypted together with `original`: any
/// other counts as come in the clear.
pub(super) fn bundled_replacement(original: &TimelineEvent) -> Option<MessageType> {
    let edit = extract_bundled_edit_json(original.raw())?;
    let edit_enc = bundled_edit_encryption_info(original.kind.unsigned_encryption_map());
    let counts = valid_edit(
        original.raw(),
        original.encryption_info().map(|info| &**info),
        &edit,
        edit_enc.as_deref(),
    );
    counts
        .then(|| replacement(&edit))
        .flatten()
        .map(|edit| edit.says)
}

/// An edit of a message, as its JSON has it.
struct Replacement {
    of: OwnedEventId,
    sent: MilliSecondsSinceUnixEpoch,
    says: MessageType,
}

/// `event` read as an edit of a message; `None` if it is something else.
fn replacement(event: &Raw<AnySyncTimelineEvent>) -> Option<Replacement> {
    let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
        SyncRoomMessageEvent::Original(event),
    ))) = event.deserialize()
    else {
        return None;
    };
    let Some(Relation::Replacement(replacement)) = event.content.relates_to else {
        return None;
    };
    Some(Replacement {
        of: replacement.event_id,
        sent: event.origin_server_ts,
        says: replacement.new_content.msgtype,
    })
}

#[cfg(any(not(target_family = "wasm"), test))]
async fn cached_room_name(room: &Room, cache: &mut HashMap<OwnedRoomId, String>) -> String {
    let id = room.room_id().to_owned();
    if let Some(name) = cache.get(&id) {
        return name.clone();
    }
    let clean = crate::text::sanitize_line(&super::names::room_name(room).await);
    cache.insert(id, clean.clone());
    clean
}

pub(super) async fn cached_sender_name(
    room: &Room,
    user_id: &UserId,
    cache: &mut HashMap<(OwnedRoomId, OwnedUserId), String>,
) -> String {
    let key = (room.room_id().to_owned(), user_id.to_owned());
    if let Some(name) = cache.get(&key) {
        return name.clone();
    }
    let member_name = member_name(room, user_id).await;
    cache.insert(key, member_name.clone());
    member_name
}

/// The name of `user_id` in `room` as the member list has it, made safe: their display
/// name, or the first part of their ID; with the ID after it where someone else in
/// the room goes by the same name.
pub(super) async fn member_name(room: &Room, user_id: &UserId) -> String {
    let member = room.get_member_no_sync(user_id).await.ok().flatten();
    let name = member
        .as_ref()
        .map(|member| crate::text::sanitize_line(member.name()))
        .filter(|name| !crate::text::is_blank(name))
        .unwrap_or_else(|| crate::text::sanitize_line(user_id.localpart()));
    if member.is_some_and(|member| member.name_ambiguous()) {
        crate::model::disambiguated(&name, user_id.as_str())
    } else {
        name
    }
}

/// Strips Tantivy query-parser syntax punctuation so partial quotes, parentheses, or URL
/// colons still work as plain-term queries when the strict parser rejects them.
#[cfg(any(not(target_family = "wasm"), test))]
pub(crate) fn sanitize_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut prev_space = true;
    for ch in query.chars() {
        let syntax = matches!(
            ch,
            '+' | '-'
                | '&'
                | '|'
                | '!'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '^'
                | '"'
                | '~'
                | '*'
                | '?'
                | ':'
                | '\\'
                | '/'
        );
        if syntax || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Flattens `text` to one safe line, keeping a bounded window centered on the first match
/// when a long message exceeds `MAX_SNIPPET_CHARS`.
pub(crate) fn window_snippet(text: &str, query: &str) -> String {
    let line = crate::text::sanitize_line(text);
    let trimmed = line.trim();
    let total = trimmed.graphemes(true).count();
    if total <= MAX_SNIPPET_CHARS {
        return trimmed.to_owned();
    }

    let match_byte = first_term_match_span(trimmed, query).map_or(0, |(start, _)| start);
    let mut start_grapheme = trimmed[..match_byte].graphemes(true).count();
    let half = MAX_SNIPPET_CHARS / 2;
    start_grapheme = start_grapheme
        .saturating_sub(half)
        .min(total.saturating_sub(MAX_SNIPPET_CHARS));
    let end_grapheme = (start_grapheme + MAX_SNIPPET_CHARS).min(total);

    let mut out = String::new();
    if start_grapheme > 0 {
        out.push('…');
    }
    for g in trimmed
        .graphemes(true)
        .skip(start_grapheme)
        .take(end_grapheme - start_grapheme)
    {
        out.push_str(g);
    }
    if end_grapheme < total {
        out.push('…');
    }
    out
}

pub(crate) fn first_term_match_span(text: &str, query: &str) -> Option<(usize, usize)> {
    let lower_text = text.to_lowercase();
    query_terms(query)
        .into_iter()
        .filter_map(|term| {
            let lower_term = term.to_lowercase();
            let byte = lower_text.find(&lower_term)?;
            let start = floor_char_in(text, &lower_text, byte)?;
            let end = floor_char_in(text, &lower_text, byte + lower_term.len())?;
            (start < end && end <= text.len()).then_some((start, end))
        })
        .min_by_key(|&(start, _)| start)
}

fn floor_char_in(orig: &str, lower: &str, lower_byte: usize) -> Option<usize> {
    // Only exact ASCII/identical scalar byte alignment guarantees 1:1 offset; fall back to
    // counting lowercase chars to stay panic-free on casefold length changes (e.g. 'ß' / 'İ').
    if orig.len() == lower.len() && orig.is_char_boundary(lower_byte) {
        return Some(lower_byte);
    }
    let prefix = lower.get(..lower_byte)?;
    let char_idx = prefix.chars().count();
    Some(
        orig.char_indices()
            .nth(char_idx)
            .map_or(orig.len(), |(byte, _)| byte),
    )
}

pub(crate) fn query_terms(query: &str) -> Vec<&str> {
    query
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '+' | '-' | '!' | '*' | '?'
                )
            })
        })
        .filter(|w| !w.is_empty() && !matches!(*w, "AND" | "OR" | "NOT"))
        .collect()
}

/// Messages and their edits as the SDK hands them over, made up for tests.
#[cfg(test)]
pub(super) mod testing {
    use matrix_sdk::Room;
    use matrix_sdk::deserialized_responses::{
        AlgorithmInfo, DecryptedRoomEvent, EncryptionInfo, TimelineEvent, UnableToDecryptInfo,
        UnableToDecryptReason, UnsignedDecryptionResult, UnsignedEventLocation, VerificationState,
    };
    use matrix_sdk::ruma::serde::Raw;
    use matrix_sdk_base::event_cache::store::EventCacheStoreLockState;
    use serde_json::{Value, json};

    /// Who wrote all of it.
    pub const ANN: &str = "@ann:localhost";

    /// How an event came.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Came {
        Encrypted,
        InTheClear,
    }

    pub fn encryption() -> EncryptionInfo {
        EncryptionInfo {
            sender: ANN.try_into().unwrap(),
            sender_device: None,
            forwarder: None,
            algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
                curve25519_key: "key".into(),
                sender_claimed_keys: Default::default(),
                session_id: Some("session".into()),
            },
            verification_state: VerificationState::Verified,
        }
    }

    pub fn text(body: &str) -> Value {
        json!({ "msgtype": "m.text", "body": body })
    }

    /// The message `id`.
    pub fn message(id: &str, content: Value) -> Value {
        json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ANN,
            "origin_server_ts": 1_000,
            "content": content,
        })
    }

    /// The edit `id`, sent at `at`, that makes `content` of the message `of`.
    pub fn edit(id: &str, of: &str, at: u64, content: Value) -> Value {
        let mut whole = content.clone();
        whole["body"] = json!(format!(
            "* {}",
            content["body"].as_str().unwrap_or_default()
        ));
        whole["m.new_content"] = content;
        whole["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": of });
        let mut event = message(id, whole);
        event["origin_server_ts"] = json!(at);
        event
    }

    pub fn event(event: &Value, came: Came) -> TimelineEvent {
        let json = event.to_string();
        match came {
            Came::InTheClear => TimelineEvent::from_plaintext(Raw::from_json_string(json).unwrap()),
            Came::Encrypted => TimelineEvent::from_decrypted(
                DecryptedRoomEvent {
                    event: Raw::from_json_string(json).unwrap(),
                    encryption_info: encryption().into(),
                    unsigned_encryption_info: None,
                },
                None,
            ),
        }
    }

    /// The message `id` as it comes when there is no key for it.
    pub fn locked(id: &str) -> TimelineEvent {
        let mut event = message(
            id,
            json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "sealed",
                "device_id": "DEVICE",
                "sender_key": "key",
                "session_id": "session",
            }),
        );
        event["type"] = json!("m.room.encrypted");
        TimelineEvent::from_utd(
            Raw::from_json_string(event.to_string()).unwrap(),
            UnableToDecryptInfo {
                session_id: Some("session".into()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        )
    }

    /// `message` with `edit` sent along by the server. `edit_came` is what the SDK found
    /// when it decrypted the edit together with an encrypted message.
    pub fn with_edit_along(
        mut message: Value,
        came: Came,
        edit: &Value,
        edit_came: Option<UnsignedDecryptionResult>,
    ) -> TimelineEvent {
        message["unsigned"] = json!({ "m.relations": { "m.replace": edit } });
        let mut event = event(&message, came);
        if let matrix_sdk::deserialized_responses::TimelineEventKind::Decrypted(decrypted) =
            &mut event.kind
        {
            decrypted.unsigned_encryption_info =
                edit_came.map(|came| [(UnsignedEventLocation::RelationsReplace, came)].into());
        }
        event
    }

    /// Puts `events` into the event cache of `room`.
    pub async fn keep(room: &Room, events: &[TimelineEvent]) {
        let client = room.client();
        let (EventCacheStoreLockState::Clean(store) | EventCacheStoreLockState::Dirty(store)) =
            client.event_cache_store().lock().await.unwrap();
        for event in events {
            store
                .save_event(room.room_id(), event.clone())
                .await
                .unwrap();
        }
    }
}

#[cfg(test)]
mod tests;
