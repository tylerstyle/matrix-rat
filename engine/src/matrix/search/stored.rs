//! A message as this device has it, with its edits: from the event cache, else from the server. One
//! that could not be read when it came is tried again, and kept if it can be read now.

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCache;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::{EventId, RoomId};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::event_cache::store::EventCacheStoreLockState;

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

pub(in crate::matrix) async fn heal_utd_event(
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

pub(in crate::matrix) async fn load_event_with_replacements(
    room: &Room,
    event_id: &EventId,
) -> Option<(TimelineEvent, Vec<TimelineEvent>)> {
    if let Some((cache, _drops)) = crate::matrix::cache::room(room).await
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
