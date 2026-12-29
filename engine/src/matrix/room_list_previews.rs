//! The line under a room's name in the list: who wrote last, and what. It is read from the store
//! (and maybe decrypted), so the list is shown without it at first and the lines come a few rooms at
//! a time, the top of the list first.
//!
//! Which message is the latest is settled in `latest.rs`. (Previews of links are in `previews.rs`.)

use anyhow::Result;
use matrix_sdk::{Client, RoomState};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;

use super::{cache, convert, latest, left, safety};
use crate::rt;

/// Rooms (from the top of the list) that get a latest-message preview.
const LATEST_ROOMS: usize = 500;

/// What the room list shows under a room's name: who wrote last, and what.
async fn latest_message(
    room: &RoomListItem,
    direct: bool,
    ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
) -> Option<String> {
    let latest::Latest {
        own,
        sender,
        profile,
        content,
    } = latest::message(room).await?;
    if !own && safety::is_ignored_in(ignored, &sender) {
        return None;
    }
    let text = convert::preview(&content);
    if text.is_empty() {
        return None;
    }
    Some(if own {
        format!("You: {text}")
    } else if direct {
        // In a chat with one person it is clear who wrote.
        text
    } else {
        format!("{}: {text}", convert::display_name(&profile, &sender))
    })
}

/// What the line of a room is made from: when this has changed, the line is worked out
/// again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PreviewStamp {
    /// The time of the room's latest message.
    latest: Option<matrix_sdk::ruma::MilliSecondsSinceUnixEpoch>,
    /// Whether the room is encrypted, `None` while that is not known: which edit of the
    /// message counts can hang on it (see [`latest::message`]).
    encrypted: Option<bool>,
}

impl PreviewStamp {
    fn of(room: &matrix_sdk::Room) -> Self {
        let state = room.encryption_state();
        Self {
            latest: room.latest_event_timestamp(),
            encrypted: (!state.is_unknown()).then(|| state.is_encrypted()),
        }
    }
}

/// Outcome of one background preview hydration task.
pub(super) struct PreviewDone {
    room_id: String,
    stamp: PreviewStamp,
    generation: u64,
    line: Option<String>,
}

/// The latest-message lines of the room list. Working one out means loading a profile
/// and reading (maybe decrypting) an event, so [`Self::cached`] is a pure in-memory
/// lookup (never blocking the initial room list), [`Self::hydrate`] fills uncached or
/// updated lines in bounded background batches (top rooms first), and results whose
/// stamp or generation changed meanwhile are dropped. Nothing is done while disabled.
#[derive(Default)]
pub(super) struct Previews {
    enabled: bool,
    /// Bumped when [`Self::lines`] is invalidated (e.g. ignored-user list changed) or
    /// previews are turned off, so stale in-flight completions are dropped.
    generation: u64,
    /// By room id: what the line was made from, and the line.
    lines: std::collections::HashMap<String, (PreviewStamp, Option<String>)>,
    /// Rooms currently hydrating in [`Self::hydrating`], keyed by room id to the
    /// stamp requested.
    in_flight: std::collections::HashMap<String, PreviewStamp>,
    /// Rooms the SDK has been asked to keep a latest message for.
    listening: std::collections::HashSet<matrix_sdk::ruma::OwnedRoomId>,
    tasks: rt::JoinSet<()>,
    hydrating: rt::JoinSet<PreviewDone>,
}

impl Previews {
    /// Bounded concurrent preview reads so top-of-list rooms fill quickly without
    /// flooding the store or starving `OpenRoom`.
    pub(super) const HYDRATE_AT_ONCE: usize = 4;

    /// Enables or disables previews, returning `true` when the setting changed.
    /// Turning previews off aborts in-flight hydration tasks and bumps [`Self::generation`].
    pub(super) fn set_enabled(&mut self, wanted: bool) -> bool {
        if self.enabled == wanted {
            return false;
        }
        self.enabled = wanted;
        if !wanted {
            self.generation = self.generation.wrapping_add(1);
            self.in_flight.clear();
            self.hydrating = rt::JoinSet::new();
        }
        true
    }

    /// Drops all cached and in-flight previews (for example when the ignored-user set
    /// changes) so no stale line can slip back into [`Self::lines`].
    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.lines.clear();
        self.in_flight.clear();
        self.hydrating = rt::JoinSet::new();
    }

    /// Asks the SDK, in the background, to track the latest message of the rooms at
    /// the top of the list that it does not track yet.
    pub(super) fn listen(
        &mut self,
        client: &Client,
        rooms: &Vector<RoomListItem>,
        left: &left::LeftRooms,
    ) {
        while self.tasks.try_join_next().is_some() {}
        if !self.enabled {
            return;
        }
        let new: Vec<_> = rooms
            .iter()
            // Not shown, and not ours any more (see `left`): no slot for those. One that
            // comes back is listened to when it does.
            .filter(|room| !left.gone(room))
            .take(LATEST_ROOMS)
            .map(|room| room.room_id().to_owned())
            .filter(|id| self.listening.insert(id.clone()))
            .collect();
        if new.is_empty() {
            return;
        }
        let client = client.clone();
        self.tasks.spawn(async move {
            // The latest messages come from the event cache, which is always on.
            if cache::of(&client).is_none() {
                return;
            }
            let Some(latest) = client.latest_events().await else {
                return;
            };
            for id in new {
                if let Err(err) = latest.listen_to_room(&id).await {
                    tracing::debug!(why = %crate::logsafe::kind(&err), "no latest message for a room");
                }
            }
        });
    }

    /// Returns the last cached preview line for `room` without doing any store I/O.
    /// Keeps showing the previous line while a newer stamp hydrates so busy rooms
    /// never blink blank on each arriving message; [`Self::invalidate`] clears `lines`
    /// so ignored senders disappear immediately.
    pub(super) fn cached(&self, room: &RoomListItem) -> Option<String> {
        if !self.enabled {
            return None;
        }
        self.lines
            .get(room.room_id().as_str())
            .and_then(|(_, line)| line.clone())
    }

    /// Resolves when one background preview hydration task finishes; never resolves while
    /// idle so it can sit directly in `tokio::select!`.
    pub(super) async fn finished(&mut self) -> Option<PreviewDone> {
        if self.hydrating.is_empty() {
            std::future::pending::<()>().await;
        }
        self.hydrating.join_next().await.and_then(Result::ok)
    }

    /// Applies one finished background hydration result against the current `rooms` list,
    /// dropping results whose generation or stamp no longer matches.
    /// Returns `true` when the displayed preview line for that room changed.
    pub(super) fn took(
        &mut self,
        done: Option<PreviewDone>,
        rooms: &Vector<RoomListItem>,
        left: &left::LeftRooms,
    ) -> bool {
        let Some(done) = done else {
            return false;
        };
        let current_stamp = rooms
            .iter()
            .find(|room| room.room_id().as_str() == done.room_id && !left.gone(room))
            .map(|room| PreviewStamp::of(room));
        self.apply_done(done, current_stamp)
    }

    /// Pure state transition for [`Self::took`], kept separate so unit tests can drive
    /// stale-stamp and generation-mismatch cases directly.
    fn apply_done(&mut self, done: PreviewDone, current_stamp: Option<PreviewStamp>) -> bool {
        if !self.enabled || done.generation != self.generation {
            return false;
        }
        if self.in_flight.get(&done.room_id) == Some(&done.stamp) {
            self.in_flight.remove(&done.room_id);
        }
        let Some(now_stamp) = current_stamp else {
            return false;
        };
        if now_stamp != done.stamp {
            return false;
        }
        let prev_visible = self
            .lines
            .get(&done.room_id)
            .and_then(|(_, line)| line.as_deref());
        let changed = prev_visible != done.line.as_deref();
        self.lines.insert(done.room_id, (now_stamp, done.line));
        changed
    }

    /// Spawns one background preview hydration task wrapped in `catch_unwind_future` so a
    /// panic caches `(stamp, None)` instead of leaving the room uncached and respawning
    /// forever, and never pollutes the worker panic slot.
    fn spawn_hydration<F>(&mut self, room_id: String, stamp: PreviewStamp, work: F)
    where
        F: std::future::Future<Output = Option<String>> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let generation = self.generation;
        self.in_flight.insert(room_id.clone(), stamp);
        self.hydrating.spawn(async move {
            let line = match crate::crash::catch_unwind_future(work).await {
                Ok(line) => line,
                Err(_) => {
                    tracing::warn!("preview hydration panicked; caching empty line for this stamp");
                    None
                }
            };
            PreviewDone {
                room_id,
                stamp,
                generation,
                line,
            }
        });
    }

    /// Drains any already-finished background hydration tasks and spawns up to
    /// [`Self::HYDRATE_AT_ONCE`] new tasks in room-list order (top rooms first, bounded
    /// by [`LATEST_ROOMS`]). Returns `true` if any drained result changed a displayed
    /// preview line. Never awaits store I/O on the session loop.
    pub(super) fn hydrate(
        &mut self,
        rooms: &Vector<RoomListItem>,
        left: &left::LeftRooms,
        ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
    ) -> bool {
        let mut changed = false;
        while let Some(ended) = self.hydrating.try_join_next() {
            changed |= self.took(ended.ok(), rooms, left);
        }
        if self.hydrating.is_empty() && !self.in_flight.is_empty() {
            // Belt-and-suspenders: if any task ended without returning `PreviewDone`
            // (for example, a panic during drop), cache `(stamp, None)` so `hydrate`
            // cannot respawn it in a tight loop.
            for (room_id, stamp) in self.in_flight.drain() {
                let prev = self.lines.insert(room_id, (stamp, None));
                if prev.and_then(|(_, line)| line).is_some() {
                    changed = true;
                }
            }
        }
        if !self.enabled {
            return changed;
        }
        for room in rooms
            .iter()
            .filter(|room| !left.gone(room))
            .filter(|room| !room.is_space() && room.state() == RoomState::Joined)
            .take(LATEST_ROOMS)
        {
            if self.hydrating.len() >= Self::HYDRATE_AT_ONCE {
                break;
            }
            let stamp = PreviewStamp::of(room);
            let id = room.room_id().as_str();
            if self.lines.get(id).is_some_and(|(seen, _)| *seen == stamp) {
                continue;
            }
            if self.in_flight.get(id) == Some(&stamp) {
                continue;
            }
            let room_id = id.to_owned();
            let room = room.clone();
            let ignored = ignored.clone();
            self.spawn_hydration(room_id, stamp, async move {
                let direct = room.is_direct().await.unwrap_or(false);
                latest_message(&room, direct, &ignored).await
            });
        }
        changed
    }
}

#[cfg(test)]
mod tests;
