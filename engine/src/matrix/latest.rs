//! The latest message of rooms that missed theirs.
//!
//! The SDK works a room's latest message out when it hears that something came into the
//! room's cache. The task that listens for that (`listen_to_updates_task` in matrix-sdk's
//! `latest_events`) is started by the first answer of the server with rooms, just before the
//! cache gets the messages of that answer, and it listens from its first turn on. On a busy
//! machine that turn can come after the messages: nobody hears of them, and the rooms are
//! left without a latest message, in the room list without a line and in a place that goes
//! by the server's order instead of the time, until something new comes in or the program is
//! started again. So the rooms are looked at once more, a moment after that answer.
//!
//! And where the latest message is an edited one, which edit counts is worked out here (see
//! [`as_it_counts`]).

use std::time::Duration;

use matrix_sdk::latest_events::LatestEventValue;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::message::Relation;
use matrix_sdk::ruma::events::{AnyMessageLikeEventContent, AnySyncTimelineEvent};
use matrix_sdk::{Client, EncryptionState, Room};
use matrix_sdk_ui::timeline::TimelineItemContent;

use super::search;
use crate::rt;

/// How long after the first answer. The SDK has long worked out by then what it heard of.
const LATER: Duration = Duration::from_secs(3);

/// Has the latest message worked out of the rooms that have none, though a message is
/// there. Once a session, when the first answer of the server has been worked in.
pub(super) async fn make_up(client: Client) {
    rt::sleep(LATER).await;
    make_up_now(&client).await;
}

async fn make_up_now(client: &Client) {
    let Some(latest) = client.latest_events().await else {
        return;
    };
    let mut made_up = 0;
    for room in client.joined_rooms() {
        // (A room without any message has none, and is not asked about: the SDK would page
        // back through all of it again.)
        if room.latest_event_timestamp().is_some() || !has_a_message(&room).await {
            continue;
        }
        // The SDK looks at the cache by itself only for a room it does not know yet.
        latest.forget_room(room.room_id()).await;
        match latest.listen_to_room(room.room_id()).await {
            Ok(_) => made_up += 1,
            Err(err) => {
                tracing::debug!(why = %crate::logsafe::kind(&err), "no latest message for a room");
            }
        }
    }
    if made_up > 0 {
        tracing::info!(rooms = made_up, "rooms had missed their latest message");
    }
}

/// Whether the newest part of the room, as the cache has it, holds a message that the SDK
/// takes for a latest one: readable, not deleted, and not only an edit.
async fn has_a_message(room: &Room) -> bool {
    let Some((cache, _handles)) = super::cache::room(room).await else {
        return false;
    };
    let Ok(events) = cache.events().await else {
        return false;
    };
    events.iter().any(|event| {
        let Ok(AnySyncTimelineEvent::MessageLike(message)) = event.raw().deserialize() else {
            return false;
        };
        matches!(
            message.original_content(),
            Some(AnyMessageLikeEventContent::RoomMessage(message))
                if !matches!(message.relates_to, Some(Relation::Replacement(_)))
        )
    })
}

/// What the latest message of `room` says; `content` is what the SDK takes it to say.
///
/// If the SDK took an edit for it, the rule for edits is asked here, as everywhere else
/// (see `source::valid_edit`) and with the encryption of the edit itself: the newest edit
/// that counts is shown, else the message as it was sent. If the message is not to be
/// found, an edit counts that was encrypted, or that is in a room that is not; `None`
/// otherwise. (Needed as of matrix-sdk 0.21.0: `latest_events/latest_event/builder.rs`.)
pub(super) async fn as_it_counts(
    room: &Room,
    content: TimelineItemContent,
) -> Option<TimelineItemContent> {
    let LatestEventValue::Remote(latest) = room.latest_event() else {
        return Some(content);
    };
    let Some(of) = search::replacement_target(&latest) else {
        return Some(content);
    };
    let found = match super::cache::room(room).await {
        Some((cache, _handles)) => cache
            .find_event_with_relations(&of, Some(vec![RelationType::Replacement]))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let Some((message, edits)) = found.filter(|(message, _)| !message.kind.is_utd()) else {
        let counts = latest.encryption_info().is_some()
            || matches!(room.encryption_state(), EncryptionState::NotEncrypted);
        return counts.then_some(content);
    };
    let counts = search::latest_edit(&message, &edits)
        .cloned()
        .unwrap_or(message);
    if counts.event_id() == latest.event_id() {
        return Some(content);
    }
    TimelineItemContent::from_event(room, counts).await
}

#[cfg(test)]
mod tests {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk_base::RoomInfoNotableUpdateReasons;
    use serde_json::json;

    use super::super::spaces::fake;
    use super::*;

    /// Whether the room gets a latest message within `time`.
    async fn gets_one(room: &Room, time: Duration) -> bool {
        let there = async {
            while room.latest_event_timestamp().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(time, there).await.is_ok()
    }

    /// The SDK's task is made to miss a message: it stops for good when more is told at
    /// once than it has room for (some 500 changes of rooms). What it does not hear on a
    /// busy machine, as it is not there yet, leaves a room in the same state: known to the
    /// SDK, with its message in the cache, and without a latest one.
    #[tokio::test]
    async fn a_room_whose_message_the_sdk_did_not_hear_of_gets_its_latest_message() {
        let syncs = std::sync::atomic::AtomicUsize::new(0);
        let said = json!({ "join": { "!missed:localhost": { "timeline": { "events": [{
            "type": "m.room.message",
            "event_id": "$m1",
            "sender": "@bob:localhost",
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": { "msgtype": "m.text", "body": "hello" },
        }] } } } });
        let server = fake::Server::answering(
            json!({ "join": {
                "!missed:localhost": fake::joined(false, vec![]),
                "!empty:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(move |request| {
                if !request.path.ends_with("/sync") {
                    return None;
                }
                let second = syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1;
                let answer = json!({ "next_batch": "s2", "rooms": said });
                second.then(|| fake::Reply::Json(answer.to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = |id: &str| client.get_room(id.try_into().unwrap()).unwrap();
        let (missed, empty) = (room("!missed:localhost"), room("!empty:localhost"));
        // It listens by now, and has found nothing in either room.
        assert!(!gets_one(&missed, Duration::from_millis(200)).await);
        tokio::task::unconstrained(async {
            for _ in 0..2_000 {
                empty
                    .update_room_info(|info| (info, RoomInfoNotableUpdateReasons::NONE))
                    .await;
            }
        })
        .await;
        client.sync_once(SyncSettings::default()).await.unwrap();
        assert!(has_a_message(&missed).await);
        assert!(
            !gets_one(&missed, Duration::from_millis(500)).await,
            "the SDK has heard of the message: this test shows nothing"
        );

        make_up_now(&client).await;
        assert!(gets_one(&missed, Duration::from_secs(5)).await);
        assert!(!has_a_message(&empty).await);
        assert!(empty.latest_event_timestamp().is_none());
    }
}
