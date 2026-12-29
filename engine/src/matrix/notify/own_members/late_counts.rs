//! What a room's messages without rules add to the SDK's counts. The SDK counts them as
//! messages that neither notify nor mention us; the rules are applied to them here, once per
//! message, beside the session's loop, and the room list adds the outcome.

use std::collections::HashMap;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCache;
use matrix_sdk::ruma::push::Action;
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedUserId, UserId};

use super::{OwnMembers, Task};
use crate::matrix::notify::event::{in_thread, is_message, redacted, rules_matched};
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
    fn to_add(self, counted: (u64, u64)) -> (u64, u64) {
        let left =
            |late: u64, before: u64, now: u64| late.saturating_sub(now.saturating_sub(before));
        (
            left(self.late.0, self.beside.0, counted.0),
            left(self.late.1, self.beside.1, counted.1),
        )
    }
}

/// What the SDK counts in a room by itself: notifications and mentions.
fn counted(room: &Room) -> (u64, u64) {
    (room.num_unread_notifications(), room.num_unread_mentions())
}

/// What late counts were made from: the SDK's count of unread messages, what it [`counted`]
/// of them by itself, and what was read last.
pub(super) type LateStamp = (u64, (u64, u64), Option<OwnedEventId>);

/// What the notification rules make of one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Late {
    notifies: bool,
    mentions: bool,
}

impl OwnMembers {
    /// Applies one completed background late-count task; returns `true` when cached counts
    /// changed so `summarize()` should re-emit the room list.
    pub(super) fn took_late<E>(
        &mut self,
        ended: Option<Result<(Task, Option<LateCountOutcome>), E>>,
    ) -> bool {
        let Some(Ok((task, outcome))) = ended else {
            return false;
        };
        let (true, Some(outcome)) = (self.late_counting.ended(&task), outcome) else {
            return false;
        };
        if outcome.done {
            self.late.remove(&task.room_id);
            self.late_stamp.remove(&task.room_id);
            let prev = self.late_cached.remove(&task.room_id);
            return prev.is_some_and(|prev| prev.late != (0, 0));
        }
        let Some(known) = self.late.get_mut(&task.room_id) else {
            return false;
        };
        *known = outcome.known;
        let prev = self
            .late_cached
            .insert(task.room_id, outcome.counts)
            .unwrap_or_default();
        prev != outcome.counts
    }

    /// Returns the last precomputed `(notifications, mentions)` among `room`'s unread
    /// messages that arrived before our membership was known. Pure in-memory lookup so
    /// `summarize()` never awaits SQLite or event-cache reads on the hot session loop.
    pub fn cached_late_counts(&self, room: &Room) -> (u64, u64) {
        if room.num_unread_messages() == 0 {
            return (0, 0);
        }
        self.late_cached
            .get(room.room_id())
            .map(|counts| counts.to_add(counted(room)))
            .unwrap_or_default()
    }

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
    async fn compute_late_counts(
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

    /// Spawns bounded background tasks to refresh late counts for rooms in [`Self::late`]
    /// whose unread count or read receipt changed.
    pub(super) fn refresh_late(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
    ) {
        if self.late.is_empty() {
            return;
        }
        if self.late_tasks.is_empty() {
            self.late_counting.rooms.clear();
        }
        for room in rooms {
            let id = room.room_id();
            if !self.late.contains_key(id) {
                continue;
            }
            let unread = room.num_unread_messages();
            if unread == 0 {
                self.late_cached.remove(id);
                self.late_stamp.remove(id);
                continue;
            }
            let stamp: LateStamp = (
                unread,
                counted(room),
                room.read_receipts()
                    .latest_active
                    .map(|receipt| receipt.event_id),
            );
            if self.late_stamp.get(id) == Some(&stamp) || self.late_counting.rooms.contains_key(id)
            {
                continue;
            }
            if self.late_tasks.len() >= Self::CHECKS_AT_ONCE {
                break;
            }
            let known = self.late.get(id).cloned().unwrap_or_default();
            self.late_stamp.insert(id.to_owned(), stamp);
            let task = self.late_counting.start(id.to_owned());
            let room: Room = (**room).clone();
            self.late_tasks.spawn(async move {
                let work = Self::compute_late_counts(room, known);
                let outcome = crate::crash::catch_unwind_future(work).await.ok();
                if outcome.is_none() {
                    tracing::warn!("own-member late-count task panicked");
                }
                (task, outcome)
            });
        }
    }
}

/// What [`unread_without_rules`] found in a room's event cache.
pub(super) struct Unread<'a> {
    /// The unread messages the SDK took in without notification rules, or with none that
    /// matched (once reloaded from its store the first look like the second), newest first.
    without_rules: Vec<&'a TimelineEvent>,
    /// Whether the room's newest message (not in a thread) came with rules for certain:
    /// one of them matched.
    newest_has_rules: bool,
    /// How many of the messages looked at the SDK counts as unread, with rules or without.
    messages: u64,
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

#[cfg(test)]
mod tests;
