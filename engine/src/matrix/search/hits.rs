//! One search: what the index gives, made into the lines that the window shows, a few at a time. A
//! message that was edited is shown once and as it reads now; nothing is shown from people who are
//! ignored or from rooms that were left. The browser has no index, and its answer to every search
//! is in `search.rs`.

use std::collections::{HashMap, HashSet};

#[cfg(not(target_family = "wasm"))]
use futures::StreamExt;
use jiff::ZonedDateTime;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::room::message::Relation;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::{EventId, OwnedRoomId, OwnedUserId};
use matrix_sdk::{Client, RoomState};
use tokio::sync::watch;

use super::SearchHit;
use super::edits::{extract_event_text, replacement_target};
use super::names::{cached_room_name, cached_sender_name};
use super::stored::load_event_with_replacements;
use super::words::{sanitize_query, window_snippet};
use crate::matrix::left::LeftRooms;
use crate::matrix::safety::{IgnoredSet, is_ignored_in};
use crate::matrix::{MatrixEvent, convert};
use crate::time::Zone;

#[cfg(any(not(target_family = "wasm"), test))]
const SEARCH_BATCH_SIZE: usize = 16;

#[cfg(any(not(target_family = "wasm"), test))]
const MAX_SEARCH_RESULTS: usize = 200;

#[cfg(not(target_family = "wasm"))]
pub(super) async fn run_search(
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
    // `matrix/left.rs`): its messages are kept in the index until the session ends.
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
        .and_then(|at| Zone::Local.at_millis(u64::from(at.get())))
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

#[cfg(test)]
mod tests;
