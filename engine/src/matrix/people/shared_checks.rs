//! What is remembered between two looks for shared rooms, so that each look gets further than the
//! one before: what the server said of somebody in a room ([`SharedRoomChecks`]), and the rooms
//! that it gave no answer for a moment ago ([`MemberSyncCooldown`]).
//!
//! News of a room's members make its remembered answers go, also one that is still on its way. The
//! limits stand in `shared_rooms.rs`, with the reasons for them.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use super::shared_rooms::{
    SHARED_ROOM_CHECK_CAP, SHARED_ROOM_CHECK_TTL, SHARED_ROOM_COOLDOWN, SHARED_ROOM_COOLDOWN_CAP,
    SHARED_ROOM_INVALIDATION_CAP, SHARED_ROOM_INVALIDATION_TTL,
};
use crate::matrix::direct::Door;
use crate::time::Instant;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum MembershipCheck {
    Member {
        display_name: Option<String>,
        avatar: Option<String>,
    },
    NotMember,
}

impl fmt::Debug for MembershipCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Member {
                display_name,
                avatar,
            } => f
                .debug_struct("Member")
                .field("has_name", &display_name.is_some())
                .field("has_avatar", &avatar.is_some())
                .finish(),
            Self::NotMember => f.write_str("NotMember"),
        }
    }
}

#[derive(Clone)]
struct CheckedEntry {
    status: MembershipCheck,
    at: Instant,
}

#[derive(Default)]
struct SharedRoomChecksState {
    entries: HashMap<String, HashMap<String, CheckedEntry>>,
    room_invalidated: HashMap<String, Instant>,
    user_invalidated: HashMap<String, HashMap<String, Instant>>,
    /// Latest `clear` timestamp, or the timestamp of the oldest evicted invalidation mark when
    /// `SHARED_ROOM_INVALIDATION_CAP` is reached (fail-closed for older in-flight answers).
    cleared_at: Option<Instant>,
}

impl SharedRoomChecksState {
    fn is_invalidated_since(&self, room_id: &str, user_id: &str, asked_at: Instant) -> bool {
        self.cleared_at.is_some_and(|at| at >= asked_at)
            || self
                .room_invalidated
                .get(room_id)
                .is_some_and(|&at| at >= asked_at)
            || self
                .user_invalidated
                .get(room_id)
                .and_then(|users| users.get(user_id))
                .is_some_and(|&at| at >= asked_at)
    }

    fn prune_invalidations(&mut self, now: Instant) {
        self.room_invalidated
            .retain(|_, at| now.saturating_duration_since(*at) < SHARED_ROOM_INVALIDATION_TTL);
        self.user_invalidated.retain(|_, users| {
            users.retain(|_, at| now.saturating_duration_since(*at) < SHARED_ROOM_INVALIDATION_TTL);
            !users.is_empty()
        });
    }

    fn invalidation_count(&self) -> usize {
        self.room_invalidated.len()
            + self
                .user_invalidated
                .values()
                .map(HashMap::len)
                .sum::<usize>()
    }

    fn evict_oldest_invalidation(&mut self) {
        enum Oldest<'a> {
            Room(Instant, &'a str),
            User(Instant, &'a str, &'a str),
        }
        impl Oldest<'_> {
            fn at(&self) -> Instant {
                match self {
                    Self::Room(at, _) | Self::User(at, _, _) => *at,
                }
            }
        }
        let mut oldest: Option<Oldest<'_>> = None;
        for (rid, &at) in &self.room_invalidated {
            if oldest.as_ref().is_none_or(|o| at < o.at()) {
                oldest = Some(Oldest::Room(at, rid.as_str()));
            }
        }
        for (rid, users) in &self.user_invalidated {
            for (uid, &at) in users {
                if oldest.as_ref().is_none_or(|o| at < o.at()) {
                    oldest = Some(Oldest::User(at, rid.as_str(), uid.as_str()));
                }
            }
        }
        let evicted = match oldest {
            Some(Oldest::Room(at, rid)) => Some((at, rid.to_owned(), None)),
            Some(Oldest::User(at, rid, uid)) => Some((at, rid.to_owned(), Some(uid.to_owned()))),
            None => None,
        };
        let Some((evicted_at, rid, uid)) = evicted else {
            return;
        };
        match uid {
            None => {
                self.room_invalidated.remove(&rid);
            }
            Some(uid) => {
                if let Some(users) = self.user_invalidated.get_mut(&rid) {
                    users.remove(&uid);
                    if users.is_empty() {
                        self.user_invalidated.remove(&rid);
                    }
                }
            }
        }
        self.cleared_at = Some(self.cleared_at.map_or(evicted_at, |c| c.max(evicted_at)));
    }
}

/// Bounded TTL memory of per-`(room, user)` fallback membership answers.
///
/// [`Self::record`] takes `asked_at` (captured before the server query began) and refuses to
/// remember an answer if `(room_id, user_id)`, `room_id`, or the whole cache was invalidated at
/// or after `asked_at`, or if the answer already aged past [`SHARED_ROOM_INVALIDATION_TTL`].
/// Invalidation marks are pruned after [`SHARED_ROOM_INVALIDATION_TTL`] and capped at
/// [`SHARED_ROOM_INVALIDATION_CAP`] (evicting the oldest mark raises `cleared_at` to that mark's
/// timestamp so older in-flight answers fail closed).
#[derive(Clone, Default)]
pub(in crate::matrix) struct SharedRoomChecks(Arc<Mutex<SharedRoomChecksState>>);

impl SharedRoomChecks {
    pub(super) fn get(
        &self,
        room_id: &str,
        user_id: &str,
        now: Instant,
    ) -> Option<MembershipCheck> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state
            .entries
            .get(room_id)
            .and_then(|users| users.get(user_id))
            .filter(|entry| now.saturating_duration_since(entry.at) < SHARED_ROOM_CHECK_TTL)
            .map(|entry| entry.status.clone())
    }

    /// Records a completed fallback answer only if it was asked after the latest matching
    /// invalidation (targeted user, whole room, or global clear) and within
    /// [`SHARED_ROOM_INVALIDATION_TTL`] of `now`.
    pub(super) fn record(
        &self,
        room_id: String,
        user_id: String,
        status: MembershipCheck,
        asked_at: Instant,
        now: Instant,
    ) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if now.saturating_duration_since(asked_at) >= SHARED_ROOM_INVALIDATION_TTL
            || state.is_invalidated_since(&room_id, &user_id, asked_at)
        {
            return;
        }
        if state
            .entries
            .get(&room_id)
            .and_then(|users| users.get(&user_id))
            .is_some_and(|existing| existing.at > asked_at)
        {
            return;
        }
        state.prune_invalidations(now);
        state.entries.retain(|_, users| {
            users
                .retain(|_, entry| now.saturating_duration_since(entry.at) < SHARED_ROOM_CHECK_TTL);
            !users.is_empty()
        });
        let total = state.entries.values().map(HashMap::len).sum::<usize>();
        if total >= SHARED_ROOM_CHECK_CAP
            && !state
                .entries
                .get(&room_id)
                .is_some_and(|users| users.contains_key(&user_id))
            && let Some((oldest_rid, oldest_uid)) = state
                .entries
                .iter()
                .flat_map(|(rid, users)| users.iter().map(move |(uid, entry)| (entry.at, rid, uid)))
                .min_by_key(|(at, _, _)| *at)
                .map(|(_, rid, uid)| (rid.clone(), uid.clone()))
            && let Some(users) = state.entries.get_mut(&oldest_rid)
        {
            users.remove(&oldest_uid);
            if users.is_empty() {
                state.entries.remove(&oldest_rid);
            }
        }
        state.entries.entry(room_id).or_default().insert(
            user_id,
            CheckedEntry {
                status,
                at: asked_at,
            },
        );
    }

    pub(super) fn remove(&self, room_id: &str, user_id: &str) {
        self.remove_at(room_id, user_id, Instant::now());
    }

    fn remove_at(&self, room_id: &str, user_id: &str, now: Instant) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(users) = state.entries.get_mut(room_id) {
            users.remove(user_id);
            if users.is_empty() {
                state.entries.remove(room_id);
            }
        }
        state.prune_invalidations(now);
        if state.cleared_at.is_some_and(|at| at >= now)
            || state
                .room_invalidated
                .get(room_id)
                .is_some_and(|&at| at >= now)
        {
            return;
        }
        if let Some(existing) = state
            .user_invalidated
            .get_mut(room_id)
            .and_then(|users| users.get_mut(user_id))
        {
            *existing = (*existing).max(now);
            return;
        }
        if state.invalidation_count() >= SHARED_ROOM_INVALIDATION_CAP {
            state.evict_oldest_invalidation();
        }
        state
            .user_invalidated
            .entry(room_id.to_owned())
            .or_default()
            .insert(user_id.to_owned(), now);
    }

    pub(super) fn remove_room(&self, room_id: &str) {
        self.remove_room_at(room_id, Instant::now());
    }

    fn remove_room_at(&self, room_id: &str, now: Instant) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.remove(room_id);
        state.prune_invalidations(now);
        if let Some(users) = state.user_invalidated.get_mut(room_id) {
            users.retain(|_, at| *at > now);
            if users.is_empty() {
                state.user_invalidated.remove(room_id);
            }
        }
        if state.cleared_at.is_some_and(|at| at >= now) {
            return;
        }
        if let Some(existing) = state.room_invalidated.get_mut(room_id) {
            *existing = (*existing).max(now);
            return;
        }
        if state.invalidation_count() >= SHARED_ROOM_INVALIDATION_CAP {
            state.evict_oldest_invalidation();
        }
        state.room_invalidated.insert(room_id.to_owned(), now);
    }

    pub(super) fn clear(&self) {
        self.clear_at(Instant::now());
    }

    fn clear_at(&self, now: Instant) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.clear();
        let floor = state.cleared_at.map_or(now, |c| c.max(now));
        state.cleared_at = Some(floor);
        state.room_invalidated.retain(|_, at| *at > floor);
        state.user_invalidated.retain(|_, users| {
            users.retain(|_, at| *at > floor);
            !users.is_empty()
        });
    }
}

/// Per-room cooldown preventing broken or timed-out rooms from stalling every subsequent popup.
#[derive(Clone, Default)]
pub(super) struct MemberSyncCooldown {
    pub(super) failed: Arc<Mutex<HashMap<String, Instant>>>,
    /// The members of the rooms are loaded behind it.
    pub(super) door: Door,
}

impl MemberSyncCooldown {
    pub(super) fn is_cooling_down(&self, room_id: &str, now: Instant) -> bool {
        let Ok(guard) = self.failed.lock() else {
            return false;
        };
        guard
            .get(room_id)
            .is_some_and(|at| now.saturating_duration_since(*at) < SHARED_ROOM_COOLDOWN)
    }

    pub(super) fn record_failure(&self, room_id: String, now: Instant) {
        let Ok(mut guard) = self.failed.lock() else {
            return;
        };
        guard.retain(|_, at| now.saturating_duration_since(*at) < SHARED_ROOM_COOLDOWN);
        if guard.len() >= SHARED_ROOM_COOLDOWN_CAP
            && !guard.contains_key(&room_id)
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, at)| *at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(room_id, now);
    }

    pub(super) fn clear(&self, room_id: &str) {
        if let Ok(mut guard) = self.failed.lock() {
            guard.remove(room_id);
        }
    }
}

#[cfg(test)]
mod tests;
