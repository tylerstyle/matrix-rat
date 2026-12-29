//! Messages that came before the account's own membership in their room was known have no
//! notification rules, and the SDK counts them as neither notifying nor mentioning, for good. Here
//! the rules are applied to those that are still unread, and the result is what the list of rooms
//! adds to the SDK's counts ([`LateCounts`]).
//!
//! Which rooms that concerns, and when they are counted, is in `own_members.rs`.

use std::collections::HashMap;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCache;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::push::Action;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedUserId, UserId};

use super::own_members::OwnMembers;
use super::{redacted, rules_matched};
use crate::rt;

/// Outcome of one background late-notification recount.
pub(super) struct LateCountOutcome {
    pub(super) counts: LateCounts,
    pub(super) known: HashMap<OwnedEventId, Late>,
    pub(super) done: bool,
}

/// What a room's messages without rules add to the SDK's counts.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LateCounts {
    /// Notifications and mentions among them.
    pub(super) late: (u64, u64),
    /// What the SDK counted as such by itself when they were counted.
    pub(super) beside: (u64, u64),
}

impl LateCounts {
    /// What to add to the SDK's counts now that they are `counted`. It can apply the rules to
    /// a message after all (one that the server sends again, or whose key came): until the
    /// late ones are counted anew, whatever it counts more may be one of them.
    pub(super) fn to_add(self, counted: (u64, u64)) -> (u64, u64) {
        let left =
            |late: u64, before: u64, now: u64| late.saturating_sub(now.saturating_sub(before));
        (
            left(self.late.0, self.beside.0, counted.0),
            left(self.late.1, self.beside.1, counted.1),
        )
    }
}

/// What the SDK counts in a room by itself: notifications and mentions.
pub(super) fn counted(room: &Room) -> (u64, u64) {
    (room.num_unread_notifications(), room.num_unread_mentions())
}

/// What late counts were made from: the SDK's count of unread messages, what it [`counted`]
/// of them by itself, and what was read last.
pub(super) type LateStamp = (u64, (u64, u64), Option<OwnedEventId>);

/// What the notification rules make of one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Late {
    pub(super) notifies: bool,
    pub(super) mentions: bool,
}

impl OwnMembers {
    /// How far [`Self::counted_events`] goes back, in pages of [`Self::PAGE`] messages: as
    /// far as the SDK does for what was read last.
    const MOST_PAGES: usize = 20;

    pub(super) const PAGE: u16 = 30;

    /// The messages of a room as far back as the SDK counted them as unread. Once it has
    /// fetched back to what was read last it keeps only the newest of them in memory; the
    /// rest is in its store and loaded from there.
    async fn counted_events(
        room: &Room,
        cache: &RoomEventCache,
        receipt: Option<&EventId>,
    ) -> Option<Vec<TimelineEvent>> {
        let all_there = |events: &[TimelineEvent]| {
            let unread = unread_without_rules(events, receipt, room.own_user_id());
            unread.to_the_last_read || unread.messages >= room.num_unread_messages()
        };
        let events = cache.events().await.ok()?;
        if all_there(&events) {
            return Some(events);
        }
        // Held until all is read: the SDK unloads a room that nobody looks at.
        let (mut events, _looking) = cache.subscribe().await.ok()?;
        let older = async {
            for _ in 0..Self::MOST_PAGES {
                if all_there(&events) {
                    break;
                }
                let Ok(page) = cache.pagination().run_backwards_once(Self::PAGE).await else {
                    break;
                };
                let Ok(now) = cache.events().await else {
                    break;
                };
                events = now;
                if page.reached_start {
                    break;
                }
            }
        };
        // What came in time is counted.
        let _ = rt::timeout(crate::matrix::requests::STEP, older).await;
        Some(events)
    }

    /// Computes late counts for `room` off the session loop (`A4-8`).
    pub(super) async fn compute_late_counts(
        room: Room,
        known: HashMap<OwnedEventId, Late>,
    ) -> LateCountOutcome {
        // (Before the messages are read: one that is counted here meanwhile has its rules.)
        let beside = counted(&room);
        if room.num_unread_messages() == 0 {
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: false,
            };
        }
        let Some((cache, _handles)) = crate::matrix::cache::room(&room).await else {
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: false,
            };
        };
        let receipt = room
            .read_receipts()
            .latest_active
            .map(|receipt| receipt.event_id);
        let Some(events) = Self::counted_events(&room, &cache, receipt.as_deref()).await else {
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: false,
            };
        };
        let unread = unread_without_rules(&events, receipt.as_deref(), room.own_user_id());
        if unread.without_rules.is_empty() {
            // Sync hands the cache its messages in order: once the newest came with
            // rules, nothing taken in without them is still on its way.
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: unread.newest_has_rules,
            };
        }
        let (mut notifications, mut mentions) = (0, 0);
        // Only what is still unread is kept: a room can stay here for the whole session.
        let mut still = HashMap::new();
        let mut rules = None;
        for event in unread.without_rules {
            let Some(id) = event.event_id() else {
                continue;
            };
            let late = match known.get(id) {
                Some(late) => *late,
                None => {
                    if rules.is_none() {
                        rules = room.push_context().await.ok().flatten();
                    }
                    let Some(rules) = &rules else {
                        break;
                    };
                    let actions = rules.for_event(event.raw()).await;
                    Late {
                        notifies: actions.iter().any(Action::should_notify),
                        mentions: actions.iter().any(Action::is_highlight),
                    }
                }
            };
            still.insert(id.to_owned(), late);
            notifications += u64::from(late.notifies);
            mentions += u64::from(late.mentions);
        }
        LateCountOutcome {
            counts: LateCounts {
                late: (notifications, mentions),
                beside,
            },
            known: still,
            done: false,
        }
    }
}

/// What [`unread_without_rules`] found in a room's event cache.
struct Unread<'a> {
    /// The unread messages the SDK took in without notification rules, or with none that
    /// matched (once reloaded from its store the first look like the second), newest first.
    pub(super) without_rules: Vec<&'a TimelineEvent>,
    /// Whether the room's newest message (not in a thread) came with rules for certain:
    /// one of them matched.
    pub(super) newest_has_rules: bool,
    /// How many of the messages looked at the SDK counts as unread, with rules or without.
    pub(super) messages: u64,
    /// Whether the messages went back to what was read last, or to our own newest.
    to_the_last_read: bool,
}

/// The messages of a room's event cache (`events`, oldest first) that the SDK counts as
/// unread but as neither notifying nor mentioning; the same the SDK counts: those after
/// the newest of the read receipt and our own messages (which count as one), not in a
/// thread (each thread is counted apart), not redacted.
fn unread_without_rules<'a>(
    events: &'a [TimelineEvent],
    receipt: Option<&EventId>,
    own: &UserId,
) -> Unread<'a> {
    let mut unread = Unread {
        without_rules: Vec::new(),
        newest_has_rules: false,
        messages: 0,
        to_the_last_read: false,
    };
    let mut newest = true;
    for event in events.iter().rev() {
        let raw = event.raw();
        if in_thread(raw) {
            continue;
        }
        if std::mem::take(&mut newest) {
            unread.newest_has_rules = rules_matched(event);
        }
        if receipt.is_some() && event.event_id() == receipt {
            unread.to_the_last_read = true;
            break;
        }
        if raw
            .get_field::<OwnedUserId>("sender")
            .ok()
            .flatten()
            .as_deref()
            == Some(own)
        {
            unread.to_the_last_read = true;
            break;
        }
        if redacted(raw) {
            continue;
        }
        unread.messages += u64::from(is_message(raw));
        if !rules_matched(event) {
            unread.without_rules.push(event);
        }
    }
    unread
}

/// Whether an event is one that the SDK counts as a message (its `marks_as_unread`): text,
/// a sticker or a poll, or an encrypted one, and no edit.
pub(super) fn is_message(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let kind = raw.get_field::<String>("type").ok().flatten();
    if !matches!(
        kind.as_deref(),
        Some(
            "m.room.message"
                | "m.room.encrypted"
                | "m.sticker"
                | "m.message"
                | "org.matrix.msc1767.message"
                | "m.poll.start"
                | "org.matrix.msc3381.poll.start"
                | "m.poll.end"
                | "org.matrix.msc3381.poll.end"
        )
    ) {
        return false;
    }
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to")?.get("rel_type")?.as_str())
        != Some("m.replace")
}

/// Whether an event is in a thread, as the SDK tells (`m.thread` with its root).
fn in_thread(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to"))
        .is_some_and(|relation| {
            relation.get("rel_type").and_then(serde_json::Value::as_str) == Some("m.thread")
                && relation
                    .get("event_id")
                    .is_some_and(serde_json::Value::is_string)
        })
}

#[cfg(test)]
mod tests;
