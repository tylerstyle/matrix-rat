//! Messages that are pinned in a room, and messages sent on to another one.
//!
//! | File | Holds |
//! |---|---|
//! | `pinned.rs` | pinning, and the list of the pinned messages |
//! | `forward.rs` | a copy of a message sent to another room, with its file |
//!
//! Here: what both ask of an event, and the threads as well. Removing and banning people, and their
//! roles, are in `matrix/manage.rs`; deleting a message is in `matrix/rooms/message_actions.rs`.

mod forward;
mod pinned;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk::ruma::events::room::message::SyncRoomMessageEvent;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};

use super::convert::day_label;
use crate::time::Zone;

pub(super) use forward::forward_message;
pub(super) use pinned::{
    EventSummary, PinnedCache, SummaryKind, fetch_pinned, pin, summarize_event,
};

pub(super) fn format_day_time(ts: MilliSecondsSinceUnixEpoch) -> (String, String) {
    let Some(when) = Zone::Local.at_millis(u64::from(ts.get())) else {
        return (String::new(), String::new());
    };
    let now = Zone::Local.now();
    (day_label(&when, &now), when.strftime("%H:%M").to_string())
}

pub(super) fn is_event_redacted(event: &TimelineEvent) -> bool {
    if let Ok(raw) = serde_json::from_str::<serde_json::Value>(event.raw().json().get())
        && raw
            .get("unsigned")
            .and_then(|u| u.get("redacted_because"))
            .is_some()
    {
        return true;
    }
    matches!(
        event.raw().deserialize(),
        Ok(AnySyncTimelineEvent::MessageLike(
            AnySyncMessageLikeEvent::RoomMessage(SyncRoomMessageEvent::Redacted(_))
        ))
    )
}

#[cfg(test)]
mod tests;
