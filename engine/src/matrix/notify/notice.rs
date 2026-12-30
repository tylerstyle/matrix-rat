//! Whether a message that the notification rules let through is told, and in which words: not from
//! somebody who is ignored, not old, and not what was read already, here or on another device.

use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedTimelineEvent, TimelineEvent};
use matrix_sdk::ruma::events::receipt::{ReceiptThread, ReceiptType};
use matrix_sdk::ruma::{EventId, OwnedEventId, UserId};
use matrix_sdk::sync::Notification;
use matrix_sdk::{Client, Room};
use tokio::sync::watch;

use super::event::{describe, thread_of};
use super::{Notice, is_fresh, is_ignored};
use crate::matrix::left::LeftRooms;
use crate::matrix::safety::IgnoredSet;
use crate::text::{sanitize_line, truncate};

const BODY_COLUMNS: usize = 240;

pub(super) enum NoticeOutcome {
    Show(Notice),
    /// As [`Self::Show`], but the room's cache does not have the message: whether it is news the
    /// server alone can say (see [`super::thrown_away`]).
    Unplaced(Notice),
    Suppressed(String),
    Ignore,
}

pub(super) async fn notice(
    notification: Notification,
    room: &Room,
    client: &Client,
    ignored: &watch::Receiver<IgnoredSet>,
    left: &LeftRooms,
) -> NoticeOutcome {
    // Left here: a sync answer that was on its way can bring the room back, looking
    // joined and with its last messages (see `matrix::left`). Those are not news.
    if left.gone(room) {
        return NoticeOutcome::Ignore;
    }
    if !notification
        .actions
        .iter()
        .any(|action| action.should_notify())
    {
        return NoticeOutcome::Ignore;
    }
    let highlight = notification
        .actions
        .iter()
        .any(|action| action.is_highlight());
    let room_name = crate::matrix::names::room_name(room).await;
    let mut thread = None;
    let mut place = Place::News;
    let (sender, body) = match &notification.event {
        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
            thread = thread_of(raw.json().get());
            let Ok(event) = raw.deserialize() else {
                return NoticeOutcome::Ignore;
            };
            // `m.rtc.notification` is handled by `calls::Calls` as `CallRinging`.
            if crate::matrix::calls::is_rtc_notification(&event) {
                return NoticeOutcome::Ignore;
            }
            if Some(event.sender()) == client.user_id() {
                return NoticeOutcome::Ignore;
            }
            if !is_fresh(event.origin_server_ts()) {
                return NoticeOutcome::Ignore;
            }
            if is_ignored(client, ignored, event.sender()) {
                return NoticeOutcome::Suppressed(room.room_id().to_string());
            }
            place = place_in_the_cache(room, event.event_id(), thread.as_deref()).await;
            if place == Place::BehindUs {
                return NoticeOutcome::Ignore;
            }
            let sender = crate::matrix::search::member_name(room, event.sender()).await;
            (sender, describe(&event))
        }
        // An invitation: only the bare facts are known.
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => {
            let inviter: Option<matrix_sdk::ruma::OwnedUserId> = match room.invite_details().await {
                Ok(invite) => Some(invite.inviter_id),
                Err(_) => serde_json::from_str::<serde_json::Value>(raw.json().get())
                    .ok()
                    .and_then(|value| value.get("sender")?.as_str()?.try_into().ok()),
            };
            if let Some(user) = &inviter
                && is_ignored(client, ignored, user)
            {
                return NoticeOutcome::Suppressed(room.room_id().to_string());
            }
            (String::new(), "You are invited to this room".to_owned())
        }
    };
    let notice = Notice {
        room_id: room.room_id().to_string(),
        room: sanitize_line(&room_name),
        sender: sanitize_line(&sender),
        body: truncate(sanitize_line(&body).trim(), BODY_COLUMNS),
        highlight,
        thread,
    };
    if place == Place::Unknown {
        NoticeOutcome::Unplaced(notice)
    } else {
        NoticeOutcome::Show(notice)
    }
}

/// Where a message stands in its room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// It is none of the news: it was read, or written before we joined.
    BehindUs,
    News,
    /// It is not among the messages that were looked at, so their order says nothing of it.
    Unknown,
}

/// Whether `event_id` appears in `events` (oldest first) at or before any event
/// carrying one of our stored read receipts (`receipts`).
///
/// Walks from newest to oldest so a duplicate re-delivered later in the stream is
/// judged by its latest position (matching the SDK's `find_and_process_events`).
/// Never uses clocks (`receipt.ts` vs `origin_server_ts`), because late-arriving
/// bridged or federated messages can carry an `origin_server_ts` older than a receipt
/// that was sent before they arrived in the room's stream. Returns `false` whenever
/// ordering is not known locally.
pub(super) fn at_or_before_receipt_in_stream(
    events: &[TimelineEvent],
    event_id: &EventId,
    receipts: &[OwnedEventId],
) -> bool {
    let mut seen_receipt = false;
    for event in events.iter().rev() {
        let Some(id) = event.event_id() else {
            continue;
        };
        if receipts
            .iter()
            .any(|receipt| receipt.as_str() == id.as_str())
        {
            seen_receipt = true;
        }
        if id == event_id {
            return seen_receipt;
        }
    }
    false
}

/// Whether the message `event_id` stands before the event with which we came into the room, as
/// `events` (oldest first) has them: with a join the server sends the last messages from before
/// it as well. (By that order, not by clocks: see [`at_or_before_receipt_in_stream`]. If the
/// join is not among them, they are all from after it.)
fn before_we_joined(events: &[TimelineEvent], own: &UserId, event_id: &EventId) -> bool {
    let mut joined = false;
    for event in events.iter().rev() {
        joined = joined || is_our_join(event, own);
        if event.event_id().is_some_and(|id| id == event_id) {
            return joined;
        }
    }
    false
}

/// Whether we came into the room with `event`. (A new name or picture of ours looks the same but
/// for what was there before.)
fn is_our_join(event: &TimelineEvent, own: &UserId) -> bool {
    #[derive(serde::Deserialize)]
    struct Member {
        #[serde(rename = "type")]
        kind: String,
        content: Membership,
        #[serde(default)]
        unsigned: Before,
    }
    #[derive(serde::Deserialize)]
    struct Membership {
        membership: Option<String>,
    }
    #[derive(Default, serde::Deserialize)]
    struct Before {
        prev_content: Option<Membership>,
    }
    let joined = |content: &Membership| content.membership.as_deref() == Some("join");
    // (Most are messages: they have no state key.)
    let whose = event.raw().get_field::<String>("state_key").ok().flatten();
    whose.as_deref() == Some(own.as_str())
        && serde_json::from_str::<Member>(event.raw().json().get()).is_ok_and(|member| {
            member.kind == "m.room.member"
                && joined(&member.content)
                && !member.unsigned.prev_content.as_ref().is_some_and(joined)
        })
}

/// Where the message `event_id` of `room` (in `thread`, if it belongs to one) stands by what the
/// room's cache holds. Store and event-cache reads only (no network).
///
/// The SDK fills the cache from an answer of the server before it tells of the messages in it, so
/// they are there by now, but for those that it does not take in at all ([`super::thrown_away`]).
/// Where the cache cannot be read, a message is news: one told too many rather than one missed.
async fn place_in_the_cache(room: &Room, event_id: &EventId, thread: Option<&str>) -> Place {
    let receipts = own_receipts(room, thread).await;
    if receipts.iter().any(|receipt| **receipt == *event_id) {
        return Place::BehindUs;
    }
    let Some((cache, _handles)) = crate::matrix::cache::room(room).await else {
        return Place::News;
    };
    match cache.events().await {
        Ok(events) => place_among(&events, room.own_user_id(), event_id, &receipts),
        Err(err) => {
            tracing::debug!(
                why = %crate::logsafe::event_cache(&err),
                "could not read event cache for the order of a notice"
            );
            Place::News
        }
    }
}

/// Where the message `event_id` of `room` (in `thread`, if it belongs to one) stands among
/// `events`, messages of the room in its order, oldest first.
pub(super) async fn place(
    room: &Room,
    events: &[TimelineEvent],
    event_id: &EventId,
    thread: Option<&str>,
) -> Place {
    let receipts = own_receipts(room, thread).await;
    place_among(events, room.own_user_id(), event_id, &receipts)
}

/// Where the message `event_id` stands among `events` (oldest first), if we (`own`) have read up to
/// `receipts`. It is behind us if it is one of those, or stands before one, or before our own join.
fn place_among(
    events: &[TimelineEvent],
    own: &UserId,
    event_id: &EventId,
    receipts: &[OwnedEventId],
) -> Place {
    if receipts.iter().any(|receipt| **receipt == *event_id) {
        return Place::BehindUs;
    }
    if !has(events, event_id) {
        return Place::Unknown;
    }
    if at_or_before_receipt_in_stream(events, event_id, receipts)
        || before_we_joined(events, own, event_id)
    {
        Place::BehindUs
    } else {
        Place::News
    }
}

pub(super) fn has(events: &[TimelineEvent], event_id: &EventId) -> bool {
    let mut ids = events.iter().rev().filter_map(TimelineEvent::event_id);
    ids.any(|id| id == event_id)
}

/// What our own receipts in `room` point at that count for its message, or for one in `thread`:
/// the public (`m.read`) and the private one (`m.read.private`), each for the whole room and for
/// the thread. (The room's `"main"` receipt says nothing about threads, and counts for the
/// messages outside of them.)
async fn own_receipts(room: &Room, thread: Option<&str>) -> Vec<OwnedEventId> {
    let own = room.own_user_id();
    let scoped = match thread {
        Some(root) => OwnedEventId::try_from(root).ok().map(ReceiptThread::Thread),
        None => Some(ReceiptThread::Main),
    };
    let mut receipts = Vec::new();
    for receipt_thread in [Some(ReceiptThread::Unthreaded), scoped]
        .into_iter()
        .flatten()
    {
        for kind in [ReceiptType::Read, ReceiptType::ReadPrivate] {
            match room.load_user_receipt(kind, &receipt_thread, own).await {
                Ok(Some((seen_at, _receipt))) => receipts.push(seen_at),
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "could not load own read receipt for notice"
                    );
                }
            }
        }
    }
    receipts
}

#[cfg(test)]
mod tests;
