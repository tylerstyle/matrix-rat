//! The rooms that the user shares with somebody ([`collect_shared_rooms`]).
//!
//! The store does not know all of them: the members of a room that was not opened may never have
//! been loaded, and somebody can have left since. So the server is asked about some rooms, within
//! the limits below, and what it said is kept for the next look (`shared_checks.rs`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::{Client, Room, RoomMemberships, RoomState};

use super::in_room::{SingleMemberFetch, fetch_single_member_state, member_from_list};
use super::shared_checks::{MemberSyncCooldown, MembershipCheck, SharedRoomChecks};
use super::{UserSharedRoom, clean_name, room_name};
use crate::matrix::direct::{Door, Unsaid};
use crate::matrix::left::LeftRooms;
use crate::matrix::safety;
use crate::rt;
use crate::time::Instant;

/// Policy bounds for falling back to server queries in [`collect_shared_rooms`] when a room's
/// local member store is unsynced or stale:
/// - Rooms with a known member count `1..=SHARED_ROOM_MAX_MEMBERS` use `room.get_member`
///   (`/members`) once so future popups hit the SDK cache with zero network calls.
/// - Rooms with an unknown member count (`0` joined), larger unsynced rooms
///   (`> SHARED_ROOM_MAX_MEMBERS`), and stale-synced rooms query only `m.room.member/{target}`
///   via `GET /state/...` to avoid multi-megabyte payloads and Megolm key rotation.
/// - Per-`(room, user)` answers (`Member` / `NotMember`) are remembered in [`SharedRoomChecks`]
///   for `SHARED_ROOM_CHECK_TTL` (capped at `SHARED_ROOM_CHECK_CAP`) so successive popups
///   advance past already-checked rooms, and invalidated by sync member events, limited syncs,
///   room leaves, or lagged sync broadcasts. Invalidation timestamps are kept for
///   `SHARED_ROOM_INVALIDATION_TTL` (capped at `SHARED_ROOM_INVALIDATION_CAP`) so an in-flight
///   answer asked before an invalidation is refused instead of overwriting it.
/// - At most `SHARED_ROOM_MAX_SYNCS` rooms are queried per popup, prioritized DMs-first, then
///   known smallest member count first, then unknown-count (`0`) rooms last within their tier,
///   up to `SHARED_ROOM_CONCURRENCY` in flight and a shared `SHARED_ROOM_SYNC_TIMEOUT` deadline;
///   errored/timed-out rooms enter `SHARED_ROOM_COOLDOWN`. What the rooms without the person in
///   the store leave of that number goes to the rooms with them in it, which they may have left.
/// - Nobody waits longer than `SHARED_ROOM_STORED_TIMEOUT` for what is asked about a room that the
///   store has them in: what is not in by then goes by the store, and the next popup asks again.
pub(super) const SHARED_ROOM_MAX_MEMBERS: u64 = 250;
const SHARED_ROOM_MAX_SYNCS: usize = 12;
const SHARED_ROOM_CONCURRENCY: usize = 4;
const SHARED_ROOM_SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const SHARED_ROOM_STORED_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const SHARED_ROOM_COOLDOWN: Duration = Duration::from_secs(300);
pub(super) const SHARED_ROOM_COOLDOWN_CAP: usize = 512;
pub(super) const SHARED_ROOM_CHECK_TTL: Duration = Duration::from_secs(300);
pub(super) const SHARED_ROOM_CHECK_CAP: usize = 2048;
/// Longer than any single check (`KEYS_TIMEOUT` / `SHARED_ROOM_SYNC_TIMEOUT` = 5 s) can stay in
/// flight so invalidations arriving during a query are still present when `record` runs.
pub(super) const SHARED_ROOM_INVALIDATION_TTL: Duration = Duration::from_secs(60);
pub(super) const SHARED_ROOM_INVALIDATION_CAP: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FallbackMode {
    SyncMembers,
    SingleStateEvent,
}

#[derive(Clone, PartialEq, Eq)]
struct FallbackCandidate {
    room_id: String,
    direct: bool,
    members_count: u64,
    mode: FallbackMode,
}

/// Hand-written: which room stays out of logs.
impl fmt::Debug for FallbackCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FallbackCandidate")
            .field("direct", &self.direct)
            .field("members_count", &self.members_count)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

enum FallbackCheck {
    Matched {
        room: UserSharedRoom,
        display_name: Option<String>,
        avatar: Option<String>,
    },
    NotMember,
    /// Also where its time was up before the server said anything.
    Failed,
    /// Nobody could ask, for the write fence is up. That says nothing about the room.
    Fenced,
}

pub(super) struct SharedRoomsResult {
    pub(super) rooms: Vec<UserSharedRoom>,
    pub(super) incomplete: bool,
    pub(super) member_name: Option<String>,
    pub(super) member_avatar: Option<String>,
}

pub(super) async fn build_shared_room(room: &Room, state: RoomState) -> UserSharedRoom {
    let name = room_name(room).await;
    let direct = room.is_direct().await.unwrap_or(false);
    UserSharedRoom {
        room_id: room.room_id().to_string(),
        name,
        direct,
        invited: state == RoomState::Invited,
    }
}

/// How many are in `room` or invited, as far as that is known: 0 where it is not.
fn known_members(room: &Room) -> u64 {
    match room.joined_members_count() {
        0 => 0,
        joined => joined.saturating_add(room.invited_members_count()),
    }
}

pub(super) fn sort_shared_rooms(rooms: &mut [UserSharedRoom]) {
    rooms.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.room_id.cmp(&b.room_id))
    });
}

fn classify_fallback(
    members_synced: bool,
    stored_joined: u64,
    joined_count: u64,
    invited_count: u64,
) -> Option<FallbackMode> {
    if !members_synced {
        let total = joined_count.saturating_add(invited_count);
        if joined_count > 0 && total <= SHARED_ROOM_MAX_MEMBERS {
            Some(FallbackMode::SyncMembers)
        } else {
            Some(FallbackMode::SingleStateEvent)
        }
    } else if stored_joined < joined_count {
        Some(FallbackMode::SingleStateEvent)
    } else {
        None
    }
}

/// Returns selected fallback rooms plus whether any candidates were skipped due to cooldown or cap.
fn select_fallback_candidates(
    mut candidates: Vec<FallbackCandidate>,
    cooldown: &MemberSyncCooldown,
    now: Instant,
    most: usize,
) -> (Vec<FallbackCandidate>, bool) {
    let total = candidates.len();
    candidates.retain(|c| !cooldown.is_cooling_down(&c.room_id, now));
    let candidates = first_candidates(candidates, most);
    let left_unqueried = candidates.len() < total;
    (candidates, left_unqueried)
}

/// The `most` rooms to ask about first.
fn first_candidates(mut candidates: Vec<FallbackCandidate>, most: usize) -> Vec<FallbackCandidate> {
    let rank = |count: u64| (count == 0, count);
    candidates.sort_by(|a, b| {
        b.direct
            .cmp(&a.direct)
            .then_with(|| rank(a.members_count).cmp(&rank(b.members_count)))
            .then_with(|| a.room_id.cmp(&b.room_id))
    });
    candidates.truncate(most);
    candidates
}

async fn fallback_check_room(
    room: &Room,
    target: &UserId,
    mode: FallbackMode,
    door: &Door,
) -> FallbackCheck {
    let matched = match mode {
        FallbackMode::SyncMembers => match member_from_list(room, target, door).await {
            Ok(Some(member))
                if matches!(
                    *member.membership(),
                    MembershipState::Join | MembershipState::Invite
                ) =>
            {
                Some((
                    clean_name(member.display_name()),
                    member.avatar_url().and_then(safety::safe_mxc),
                ))
            }
            Ok(_) => None,
            Err(Unsaid::Blocked(_)) => return FallbackCheck::Fenced,
            Err(_) => return FallbackCheck::Failed,
        },
        FallbackMode::SingleStateEvent => match fetch_single_member_state(room, target).await {
            SingleMemberFetch::Found(m)
                if matches!(
                    m.membership,
                    MembershipState::Join | MembershipState::Invite
                ) =>
            {
                Some((m.raw_display_name, m.avatar_url))
            }
            SingleMemberFetch::Found(_) | SingleMemberFetch::NotFound => None,
            SingleMemberFetch::Failed => return FallbackCheck::Failed,
        },
    };
    match matched {
        Some((display_name, avatar)) => FallbackCheck::Matched {
            room: build_shared_room(room, RoomState::Joined).await,
            display_name,
            avatar,
        },
        None => FallbackCheck::NotMember,
    }
}

/// Discovers shared rooms (`Join` / `Invite`) with `target`, falling back boundedly when a
/// joined non-space room's member store is unsynced or stale.
///
/// Sliding sync loads members lazily (`$LAZY` + `$ME`), so rooms not opened in the current
/// session may still have `are_members_synced() == false`, or `are_members_synced() == true`
/// with a stale cached count if an early `OwnMembers` sync ran before `target` joined:
/// 1. Pass 1 reads only the local SDK member store (zero HTTP requests), but for what the
///    server said of a room within [`SHARED_ROOM_CHECK_TTL`].
/// 2. Pass 2 checks [`SharedRoomChecks`] for remembered per-`(room, user)` answers from
///    recent popups, then considers remaining joined non-space rooms not resolved in Pass 1
///    (skipping any room already checked via `context_room_info` or inside
///    [`SHARED_ROOM_COOLDOWN`]). Candidates are ordered DMs-first, then known smallest member
///    count first, then unknown-count (`0`) rooms last within their tier, truncated to
///    [`SHARED_ROOM_MAX_SYNCS`], and queried with at most [`SHARED_ROOM_CONCURRENCY`] in flight
///    under a shared [`SHARED_ROOM_SYNC_TIMEOUT`] deadline:
///    - Unsynced rooms with `1..=SHARED_ROOM_MAX_MEMBERS` joined/invited members have their
///      list loaded, filling the SDK store once so subsequent popups hit Pass 1 with no network
///      calls. (Given up at the write fence, that is no failure of the room's.)
///    - Rooms with an unknown member count (`0` joined), larger unsynced rooms, and
///      stale-synced rooms (`stored_joined < joined_members_count()`) query only
///      `m.room.member/{target}` so huge `/members` responses and full-member Megolm key
///      rotations are avoided.
///
/// 3. The store can have them in a room that they have left: a server may tell of that in the
///    timeline only, which nobody hears while the sync is down. What pass 2 left of
///    [`SHARED_ROOM_MAX_SYNCS`] asks the server about these rooms, in the same order, and once
///    all of pass 2 is asked: they take no place from it. Where the server does not say, not
///    within [`SHARED_ROOM_STORED_TIMEOUT`], or nobody asked yet, the room is named as the store
///    has it. That is no failure of the room's: the next popup asks again.
///
/// About ourselves nobody has to be asked: we share the rooms that we are in.
///
/// Completed outcomes are recorded in [`SharedRoomChecks`] for [`SHARED_ROOM_CHECK_TTL`];
/// rooms of pass 2 whose fallback errors or misses the deadline enter [`SHARED_ROOM_COOLDOWN`].
/// Sets `incomplete = true` when fallback checks left candidates unqueried or failed/timed out.
pub(super) async fn collect_shared_rooms(
    client: &Client,
    left: &LeftRooms,
    target: &UserId,
    skip_room_id: Option<&str>,
    cooldown: &MemberSyncCooldown,
    checks: &SharedRoomChecks,
) -> SharedRoomsResult {
    let mut rooms_out = Vec::new();
    let mut raw_candidates = Vec::new();
    let mut by_the_store = Vec::new();
    let mut candidate_rooms: HashMap<String, Room> = HashMap::new();
    // What they are called in a room, and their picture there.
    let mut looks: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    let is_self = client.user_id() == Some(target);
    let now = Instant::now();

    for room in client.rooms() {
        let state = room.state();
        // Not a room left here, which can look joined while it is not (see
        // `crate::matrix::left`).
        if !matches!(state, RoomState::Joined | RoomState::Invited) || left.gone(&room) {
            continue;
        }
        let rid = room.room_id().to_string();
        let can_ask = state == RoomState::Joined
            && !room.is_space()
            && !is_self
            && skip_room_id.is_none_or(|skip| skip != rid);
        if can_ask && let Some(cached) = checks.get(&rid, target.as_str(), now) {
            match cached {
                MembershipCheck::Member {
                    display_name,
                    avatar,
                } => {
                    looks.push((rid, display_name, avatar));
                    rooms_out.push(build_shared_room(&room, state).await);
                }
                MembershipCheck::NotMember => {}
            }
            continue;
        }
        if let Ok(Some(member)) = room.get_member_no_sync(target).await {
            if matches!(
                *member.membership(),
                MembershipState::Join | MembershipState::Invite
            ) {
                let picture = member.avatar_url().and_then(safety::safe_mxc);
                looks.push((rid.clone(), clean_name(member.display_name()), picture));
                if !room.is_space() {
                    let shared = build_shared_room(&room, state).await;
                    if can_ask {
                        by_the_store.push(FallbackCandidate {
                            room_id: rid.clone(),
                            direct: shared.direct,
                            members_count: known_members(&room),
                            mode: FallbackMode::SingleStateEvent,
                        });
                        candidate_rooms.insert(rid, room);
                    }
                    rooms_out.push(shared);
                }
            }
            continue;
        }
        if !can_ask {
            if is_self && !room.is_space() {
                rooms_out.push(build_shared_room(&room, state).await);
            }
            continue;
        }

        let joined_count = room.joined_members_count();
        let invited_count = room.invited_members_count();
        let members_synced = room.are_members_synced();
        let stored_joined = if members_synced {
            room.members_no_sync(RoomMemberships::JOIN)
                .await
                .map(|m| m.len() as u64)
                .unwrap_or(0)
        } else {
            0
        };
        let Some(mode) =
            classify_fallback(members_synced, stored_joined, joined_count, invited_count)
        else {
            continue;
        };

        let direct = room.is_direct().await.unwrap_or(false);
        raw_candidates.push(FallbackCandidate {
            room_id: rid.clone(),
            direct,
            members_count: known_members(&room),
            mode,
        });
        candidate_rooms.insert(rid, room);
    }

    let (mut chosen, mut incomplete) =
        select_fallback_candidates(raw_candidates, cooldown, now, SHARED_ROOM_MAX_SYNCS);
    let most = SHARED_ROOM_MAX_SYNCS - chosen.len();
    let again = first_candidates(by_the_store, most);
    let named: HashSet<String> = again.iter().map(|it| it.room_id.clone()).collect();
    chosen.extend(again);
    if !chosen.is_empty() {
        let chosen_ids: Vec<String> = chosen.iter().map(|c| c.room_id.clone()).collect();
        let mut outcomes: HashMap<String, MembershipCheck> = HashMap::new();
        let mut fenced = HashSet::new();
        let began = Instant::now();
        let deadline = began + SHARED_ROOM_SYNC_TIMEOUT;
        let stored_deadline = began + SHARED_ROOM_STORED_TIMEOUT;
        let mut stream = futures::stream::iter(chosen.into_iter().filter_map(|cand| {
            let room = candidate_rooms.get(&cand.room_id)?.clone();
            let until = match named.contains(&cand.room_id) {
                true => stored_deadline,
                false => deadline,
            };
            Some(async move {
                // (A place that is free only after that is no use to it.)
                if Instant::now() >= until {
                    return (cand.room_id, FallbackCheck::Failed);
                }
                let check = fallback_check_room(&room, target, cand.mode, &cooldown.door);
                let outcome = rt::timeout_at(until, check).await;
                (cand.room_id, outcome.unwrap_or(FallbackCheck::Failed))
            })
        }))
        .buffer_unordered(SHARED_ROOM_CONCURRENCY);

        while let Ok(Some((rid, outcome))) = rt::timeout_at(deadline, stream.next()).await {
            match outcome {
                FallbackCheck::Matched {
                    room: shared,
                    display_name,
                    avatar,
                } => {
                    looks.retain(|(room, ..)| *room != rid);
                    looks.push((rid.clone(), display_name.clone(), avatar.clone()));
                    outcomes.insert(
                        rid,
                        MembershipCheck::Member {
                            display_name,
                            avatar,
                        },
                    );
                    if !named.contains(&shared.room_id) {
                        rooms_out.push(shared);
                    }
                }
                FallbackCheck::NotMember => {
                    rooms_out.retain(|room| room.room_id != rid);
                    looks.retain(|(room, ..)| *room != rid);
                    outcomes.insert(rid, MembershipCheck::NotMember);
                }
                FallbackCheck::Failed => {}
                FallbackCheck::Fenced => {
                    fenced.insert(rid);
                }
            }
        }
        drop(stream);

        let done_at = Instant::now();
        for rid in chosen_ids {
            match outcomes.remove(&rid) {
                Some(status) => {
                    cooldown.clear(&rid);
                    checks.record(rid, target.as_str().to_owned(), status, now, done_at);
                }
                // (The store's word stands, and the next look asks again.)
                None if named.contains(&rid) => {}
                None => {
                    incomplete = true;
                    if !fenced.contains(&rid) {
                        cooldown.record_failure(rid, done_at);
                    }
                }
            }
        }
    }

    sort_shared_rooms(&mut rooms_out);
    SharedRoomsResult {
        rooms: rooms_out,
        incomplete,
        member_name: looks.iter().find_map(|(_, name, _)| name.clone()),
        member_avatar: looks.iter().find_map(|(.., picture)| picture.clone()),
    }
}

#[cfg(test)]
mod tests;
