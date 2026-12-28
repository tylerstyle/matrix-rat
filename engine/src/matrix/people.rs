//! User profiles, verification status lookup, and own-profile updates.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::api::client::profile::{AvatarUrl, DisplayName, get_profile};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::member::{MembershipState, SyncRoomMemberEvent};
use matrix_sdk::ruma::events::room::power_levels::{RoomPowerLevels, UserPowerLevel};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedMxcUri, OwnedUserId, UserId};
use matrix_sdk::sync::{RoomUpdates, State as SyncState};
use matrix_sdk::{Client, Room, RoomMemberships, RoomState};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{Notify, watch};

use super::MatrixEvent;
use super::creators::Made;
use super::direct::{Door, Unsaid};
use super::left::LeftRooms;
use super::manage::{
    Failed, MemberRole, MemberStatus, RoomMember, build_member, changed, failed, numeric_level,
    role as member_role, room as resolve_room,
};
use super::on_server::{self, NoState};
use super::{requests, safety};
use crate::files::Source;
use crate::identity::IdentityKey;
use crate::picture_metadata::{self, Metadata};
use crate::rt::{self, JoinSet};
use crate::text::{is_blank, sanitize_line};
use crate::time::Instant;
use crate::upload;

/// Bound profile and cross-signing queries so an unreachable peer homeserver cannot stall the UI.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(15);
const KEYS_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);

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
const SHARED_ROOM_MAX_MEMBERS: u64 = 250;
const SHARED_ROOM_MAX_SYNCS: usize = 12;
const SHARED_ROOM_CONCURRENCY: usize = 4;
const SHARED_ROOM_SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const SHARED_ROOM_STORED_TIMEOUT: Duration = Duration::from_secs(1);
const SHARED_ROOM_COOLDOWN: Duration = Duration::from_secs(300);
const SHARED_ROOM_COOLDOWN_CAP: usize = 512;
const SHARED_ROOM_CHECK_TTL: Duration = Duration::from_secs(300);
const SHARED_ROOM_CHECK_CAP: usize = 2048;
/// Longer than any single check (`KEYS_TIMEOUT` / `SHARED_ROOM_SYNC_TIMEOUT` = 5 s) can stay in
/// flight so invalidations arriving during a query are still present when `record` runs.
const SHARED_ROOM_INVALIDATION_TTL: Duration = Duration::from_secs(60);
const SHARED_ROOM_INVALIDATION_CAP: usize = 2048;

/// Verification state of a Matrix user's cross-signing identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserVerifyStatus {
    Verified,
    Unverified,
    /// Their identity changed since it was first seen, and the new one was not accepted
    /// (or verified) yet.
    Changed,
    /// Their identity changed after it had been verified.
    Violation,
    /// They were verified and are not any more, but nothing is known of a change of theirs:
    /// most likely it is the user's own identity that was replaced.
    Lapsed,
    NoKeys,
    #[default]
    Unknown,
}

/// Which own-profile mutation completed or failed.
#[derive(Clone, PartialEq, Eq)]
pub enum OwnProfileAction {
    DisplayName,
    Avatar,
    RemoveAvatar,
}

/// Omits any unnecessary fields while preserving which action completed.
impl fmt::Debug for OwnProfileAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisplayName => f.write_str("DisplayName"),
            Self::Avatar => f.write_str("Avatar"),
            Self::RemoveAvatar => f.write_str("RemoveAvatar"),
        }
    }
}

/// Current synced profile state for the logged-in account.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct OwnProfile {
    pub display_name: Option<String>,
    /// Validated `mxc://` avatar URL from the account profile, if any.
    pub avatar: Option<String>,
    /// Synced room-member display names by room ID (`Some(None)` if explicitly cleared).
    pub room_names: BTreeMap<String, Option<String>>,
}

/// Never prints display names, avatar addresses, or room IDs to logs.
impl fmt::Debug for OwnProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnProfile")
            .field("has_display_name", &self.display_name.is_some())
            .field("has_avatar", &self.avatar.is_some())
            .field("rooms", &self.room_names.len())
            .finish()
    }
}

impl OwnProfile {
    /// Effective display name for `room_id`, falling back to global profile name or None.
    pub fn effective_display_name(&self, room_id: Option<&str>) -> Option<&str> {
        if let Some(rid) = room_id
            && let Some(entry) = self.room_names.get(rid)
        {
            return entry.as_deref();
        }
        self.display_name.as_deref()
    }

    /// Name shown for self in `room_id`: room member name, else global name, else localpart.
    pub fn display_or_localpart<'a>(
        &'a self,
        room_id: Option<&str>,
        user_id: Option<&'a str>,
    ) -> Option<String> {
        if let Some(name) = self.effective_display_name(room_id) {
            return Some(name.to_owned());
        }
        user_id.map(fallback_localpart)
    }
}

/// Extracts a human-readable fallback name from a Matrix user ID (`@alice:hs` -> `alice`).
pub fn fallback_localpart(user_id: &str) -> String {
    let trimmed = sanitize_line(user_id);
    if let Some(rest) = trimmed.strip_prefix('@')
        && let Some((local, _)) = rest.split_once(':')
        && !local.is_empty()
    {
        return local.to_owned();
    }
    trimmed
}

/// Summary of one room shared with a user shown in User Info.
#[derive(Clone, PartialEq, Eq)]
pub struct UserSharedRoom {
    pub room_id: String,
    pub name: String,
    pub direct: bool,
    pub invited: bool,
}

/// Never prints room IDs or room names to logs.
impl fmt::Debug for UserSharedRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserSharedRoom")
            .field("direct", &self.direct)
            .field("invited", &self.invited)
            .finish_non_exhaustive()
    }
}

/// What is known of somebody's membership in the room their details were opened from.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Membership {
    /// It could not be looked up (or no room was asked about): what was known before stands.
    #[default]
    Unknown,
    /// They are not in the room, not invited and not banned, or we are not in it ourselves:
    /// nothing can be done to them there.
    Gone,
    /// They are joined, invited or banned, with what we may do to them.
    Member(RoomMember),
}

impl Membership {
    pub fn member(&self) -> Option<&RoomMember> {
        match self {
            Self::Member(member) => Some(member),
            Self::Unknown | Self::Gone => None,
        }
    }

    /// Which of the three it is, for `Debug`: nothing of the person.
    fn kind(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Gone => "gone",
            Self::Member(_) => "member",
        }
    }
}

/// Full profile snapshot gathered for the User Info popup.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UserProfile {
    pub user_id: String,
    pub display_name: Option<String>,
    /// Validated `mxc://` avatar URI, if any.
    pub avatar: Option<String>,
    pub verify: UserVerifyStatus,
    /// The identity that `verify` is about, if they have one.
    pub identity: Option<IdentityKey>,
    pub shared_rooms: Vec<UserSharedRoom>,
    /// True when fallback room member checks left candidates unqueried or errored/timed out.
    pub shared_rooms_incomplete: bool,
    /// Member details & moderation permissions in the context room.
    pub room_member: Membership,
    pub room_name: Option<String>,
    /// We are in the context room, and its power levels have not arrived yet: that no step on
    /// them is offered does not mean that none is allowed.
    pub permissions_pending: bool,
    pub own_is_creator: bool,
    pub own_power_level: i64,
    pub admin_count: usize,
    pub own: bool,
    /// Optional non-fatal note if remote profile lookup failed but local data was available.
    pub note: Option<String>,
}

/// Never prints user IDs, display names, avatars, or room names to logs.
impl fmt::Debug for UserProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserProfile")
            .field("has_name", &self.display_name.is_some())
            .field("has_avatar", &self.avatar.is_some())
            .field("verify", &self.verify)
            .field("shared_rooms", &self.shared_rooms.len())
            .field("shared_rooms_incomplete", &self.shared_rooms_incomplete)
            .field("room_member", &self.room_member.kind())
            .field("permissions_pending", &self.permissions_pending)
            .field("own", &self.own)
            .finish()
    }
}

/// Tracks the latest synced or saved per-room display name for the signed-in user.
///
/// Sliding sync updates room member stores from `required_state` only, and a server may leave
/// the user's member event out of it (continuwuity does not know `$ME`), so reading only
/// `room.get_member_no_sync(own)` misses live per-room display name edits until reconnect.
/// Kept by `follow_members` and by a name set here.
#[derive(Clone, Default)]
pub struct OwnRoomNames(Arc<Mutex<BTreeMap<String, OwnInRoom>>>);

/// The user's name and picture in one room, as the last member event said.
#[derive(Clone, Default, PartialEq, Eq)]
struct OwnInRoom {
    name: Option<String>,
    /// Kept only to tell whether a member event changed anything.
    avatar: Option<OwnedMxcUri>,
}

impl OwnRoomNames {
    pub fn set(&self, room_id: &str, name: Option<String>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(room_id.to_owned())
            .or_default()
            .name = clean_name(name.as_deref());
    }

    /// Takes what a member event says of the user in a room; whether that is news.
    fn record(&self, room_id: &str, now: OwnInRoom) -> bool {
        let mut rooms = self.0.lock().unwrap_or_else(|e| e.into_inner());
        rooms.insert(room_id.to_owned(), now.clone()) != Some(now)
    }

    /// Takes what a sync response says of the user in a room; whether that is news.
    fn apply(&self, room_id: &str, member: OwnMember) -> bool {
        match member {
            OwnMember::In(now) => self.record(room_id, now),
            OwnMember::Out => self.remove(room_id),
        }
    }

    /// Whether the room was known.
    pub fn remove(&self, room_id: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(room_id)
            .is_some()
    }

    /// Forgets every room: the readers take the user's name from the SDK's store again.
    fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn get(&self, room_id: &str) -> Option<Option<String>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(room_id)
            .map(|own| own.name.clone())
    }
}

/// What a member event of the signed-in user says of them in a room.
enum OwnMember {
    /// In the room (joined, or knocking), with this name and picture.
    In(OwnInRoom),
    /// Gone from it (left, or banned).
    Out,
}

/// Whether a raw event is a member event (one look at its type).
fn is_member_event<T>(raw: &Raw<T>) -> bool {
    raw.get_field::<String>("type").ok().flatten().as_deref() == Some("m.room.member")
}

/// Target user ID (`state_key`) of a raw member event, if it is one.
fn member_state_key<T>(raw: &Raw<T>) -> Option<String> {
    is_member_event(raw)
        .then(|| raw.get_field::<String>("state_key").ok().flatten())
        .flatten()
}

/// What a member event says of the signed-in user, if it is theirs and says they are in
/// the room or gone from it.
fn own_member<T>(own: &str, raw: &Raw<T>) -> Option<OwnMember> {
    // Two fields are looked at first: most events of a response are of other kinds, or
    // of other people.
    if !is_member_event(raw)
        || raw
            .get_field::<String>("state_key")
            .ok()
            .flatten()
            .as_deref()
            != Some(own)
    {
        return None;
    }
    let ev = raw.deserialize_as_unchecked::<SyncRoomMemberEvent>().ok()?;
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma MembershipState"
    )]
    match ev.membership() {
        MembershipState::Join | MembershipState::Knock => {
            let content = ev.as_original().map(|original| &original.content);
            Some(OwnMember::In(OwnInRoom {
                name: content.and_then(|c| clean_name(c.displayname.as_deref())),
                avatar: content.and_then(|c| c.avatar_url.clone()),
            }))
        }
        MembershipState::Leave | MembershipState::Ban => Some(OwnMember::Out),
        _ => None,
    }
}

/// The signed-in user's member event in a room as one sync response leaves it, if the
/// response has one of theirs: the last in the order that ends at the room's state.
///
/// Sync v2's state (`State::Before`) is the state before the timeline: it comes first, the
/// timeline after. Sliding sync's `required_state` (`State::After`) is the state at the end
/// of the timeline: it comes last, and wins over an older member event of the user that the
/// timeline brings along (one that comes after a newer one, in a room whose history forked
/// and the server settled for the newer; or one that was redacted). The SDK keeps the room
/// in its store by the same rule. A server that leaves the user's member event out of
/// `required_state` (continuwuity does not know `$ME`) is still followed through the
/// timeline, the only place that has it then.
fn own_member_in_response(
    own: &str,
    state: &SyncState,
    timeline: &[TimelineEvent],
) -> Option<OwnMember> {
    let last_in_timeline = || {
        timeline
            .iter()
            .rev()
            .find_map(|event| own_member(own, event.raw()))
    };
    let last_in_state =
        |events: &[Raw<_>]| events.iter().rev().find_map(|raw| own_member(own, raw));
    match state {
        SyncState::Before(events) => last_in_timeline().or_else(|| last_in_state(events)),
        SyncState::After(events) => last_in_state(events).or_else(last_in_timeline),
    }
}

/// Whether a room's part of a sync response has a member event of anyone.
fn has_member_event(state: &SyncState, timeline: &[TimelineEvent]) -> bool {
    let (SyncState::Before(events) | SyncState::After(events)) = state;
    events.iter().any(is_member_event) || timeline.iter().any(|event| is_member_event(event.raw()))
}

/// Works one sync response in: notes the user's name and picture in each room it says
/// something of them, then asks with `look_again` for one more look at each room whose
/// members it changed (the look reads the name, so it is noted first). Whether the user's
/// name or picture changed anywhere.
fn note_members(
    rooms: &RoomUpdates,
    own: Option<&UserId>,
    own_room_names: &OwnRoomNames,
    shared_checks: &SharedRoomChecks,
    mut look_again: impl FnMut(&str),
) -> bool {
    let mut own_changed = false;
    for (room_id, update) in &rooms.joined {
        let room_id = room_id.as_str();
        let ours = own.and_then(|own| {
            own_member_in_response(own.as_str(), &update.state, &update.timeline.events)
        });
        own_changed |= ours.is_some_and(|member| own_room_names.apply(room_id, member));
        if has_member_event(&update.state, &update.timeline.events) {
            look_again(room_id);
        }
        if update.timeline.limited {
            shared_checks.remove_room(room_id);
        } else {
            let (SyncState::Before(state_events) | SyncState::After(state_events)) = &update.state;
            for uid in state_events.iter().filter_map(member_state_key).chain(
                update
                    .timeline
                    .events
                    .iter()
                    .filter_map(|event| member_state_key(event.raw())),
            ) {
                shared_checks.remove(room_id, &uid);
            }
        }
    }
    for (room_id, update) in &rooms.left {
        let room_id = room_id.as_str();
        own_changed |= own_room_names.remove(room_id);
        if has_member_event(&update.state, &update.timeline.events) {
            look_again(room_id);
        }
        shared_checks.remove_room(room_id);
    }
    own_changed
}

/// Follows the member events of every sync response, for the session: the user's name
/// and picture in each room (`own_room_names`), another look for the details of a room
/// whose members changed, and, when the user's own changed, their messages shown anew
/// (`own_refresh`) and their profile looked at (`people_poke`).
///
/// A response is read as a whole, not event by event through an event handler: the SDK
/// hands its handlers a room's state before its timeline, whatever the kind of state, so
/// with sliding sync an older member event of the user in the timeline came after the
/// newer state and stayed (`own_member_in_response`). And it is one look per room and
/// response, not one per event.
pub(super) async fn follow_members(
    mut updates: broadcast::Receiver<RoomUpdates>,
    own: Option<OwnedUserId>,
    own_room_names: OwnRoomNames,
    shared_checks: SharedRoomChecks,
    refresh: Arc<super::manage::Refresh>,
    own_refresh: Arc<watch::Sender<u64>>,
    people_poke: Arc<Notify>,
) {
    loop {
        let own_changed = match updates.recv().await {
            Ok(rooms) => note_members(
                &rooms,
                own.as_deref(),
                &own_room_names,
                &shared_checks,
                |room_id| {
                    super::manage::bump_refresh(&refresh, room_id);
                },
            ),
            // Responses were missed, and with them perhaps a member event of the user's:
            // what was noted may be out of date. The readers fall back on the SDK's store,
            // and everything that shows the user looks again.
            Err(RecvError::Lagged(_)) => {
                own_room_names.clear();
                shared_checks.clear();
                super::manage::bump_watched(&refresh);
                true
            }
            Err(RecvError::Closed) => break,
        };
        if own_changed {
            own_refresh.send_modify(|n| *n = n.wrapping_add(1));
            people_poke.notify_one();
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum MembershipCheck {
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
pub(super) struct SharedRoomChecks(Arc<Mutex<SharedRoomChecksState>>);

impl SharedRoomChecks {
    fn get(&self, room_id: &str, user_id: &str, now: Instant) -> Option<MembershipCheck> {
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
    fn record(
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

    fn remove(&self, room_id: &str, user_id: &str) {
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

    fn remove_room(&self, room_id: &str) {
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

    fn clear(&self) {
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
struct MemberSyncCooldown {
    failed: Arc<Mutex<HashMap<String, Instant>>>,
    /// The members of the rooms are loaded behind it.
    door: Door,
}

impl MemberSyncCooldown {
    fn is_cooling_down(&self, room_id: &str, now: Instant) -> bool {
        let Ok(guard) = self.failed.lock() else {
            return false;
        };
        guard
            .get(room_id)
            .is_some_and(|at| now.saturating_duration_since(*at) < SHARED_ROOM_COOLDOWN)
    }

    fn record_failure(&self, room_id: String, now: Instant) {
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

    fn clear(&self, room_id: &str) {
        if let Ok(mut guard) = self.failed.lock() {
            guard.remove(room_id);
        }
    }
}

/// Watches own-profile sync updates and serializes own-profile edits / user lookups.
pub struct People {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    sync_poke: Arc<Notify>,
    own_room_names: OwnRoomNames,
    shared_cooldown: MemberSyncCooldown,
    shared_checks: SharedRoomChecks,
    sync_task: rt::JoinHandle<()>,
    tasks: JoinSet<()>,
    /// Rooms left in this session (see [`super::left`]).
    left: LeftRooms,
}

impl People {
    pub(super) fn start(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        own_refresh: Arc<watch::Sender<u64>>,
        own_room_names: OwnRoomNames,
        left: LeftRooms,
        door: Door,
    ) -> Self {
        let sync_poke = Arc::new(Notify::new());
        let task_client = client.clone();
        let task_events = events.clone();
        let task_poke = sync_poke.clone();
        let task_own_room_names = own_room_names.clone();
        let task_left = left.clone();
        let sync_task = rt::spawn(async move {
            let mut panics = 0usize;
            loop {
                let step = async {
                    let profile =
                        load_own_profile(&task_client, &task_left, &task_own_room_names).await;
                    let _ = task_events.send(MatrixEvent::OwnProfile(profile));
                    own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                };
                match crate::reply_guard::run_guarded_step(
                    "people::own_profile_sync",
                    &mut panics,
                    step,
                )
                .await
                {
                    crate::reply_guard::StepOutcome::Ok => task_poke.notified().await,
                    crate::reply_guard::StepOutcome::Recovered => {}
                    crate::reply_guard::StepOutcome::Exhausted => break,
                }
            }
        });
        Self {
            client,
            events,
            sync_poke,
            own_room_names,
            shared_cooldown: MemberSyncCooldown {
                door,
                ..MemberSyncCooldown::default()
            },
            shared_checks: SharedRoomChecks::default(),
            sync_task,
            tasks: JoinSet::new(),
            left,
        }
    }

    pub fn sync_poke(&self) -> Arc<Notify> {
        self.sync_poke.clone()
    }

    pub(super) fn shared_checks(&self) -> SharedRoomChecks {
        self.shared_checks.clone()
    }

    pub fn fetch_user_profile(&mut self, request: u64, user_id: String, room_id: Option<String>) {
        self.reap();
        let client = self.client.clone();
        let events = self.events.clone();
        let own_room_names = self.own_room_names.clone();
        let shared_cooldown = self.shared_cooldown.clone();
        let shared_checks = self.shared_checks.clone();
        let left = self.left.clone();
        self.tasks
            .spawn(run_guarded_profile_fetch(request, events, async move {
                fetch_user_profile(
                    &client,
                    &left,
                    &user_id,
                    room_id.as_deref(),
                    &own_room_names,
                    &shared_cooldown,
                    &shared_checks,
                )
                .await
                .map(Box::new)
            }));
    }

    pub fn set_display_name(&mut self, name: Option<String>) {
        self.reap();
        let client = self.client.clone();
        let events = self.events.clone();
        let poke = self.sync_poke.clone();
        self.tasks.spawn(run_guarded_own_profile_action(
            "people::set_display_name",
            OwnProfileAction::DisplayName,
            "Could not update your display name.",
            events,
            async move {
                let result = set_display_name(&client, name).await;
                if result.is_ok() {
                    poke.notify_one();
                }
                result
            },
        ));
    }

    pub fn set_avatar(&mut self, source: Source, metadata: Metadata) {
        self.reap();
        let client = self.client.clone();
        let events = self.events.clone();
        let poke = self.sync_poke.clone();
        self.tasks.spawn(run_guarded_own_profile_action(
            "people::set_avatar",
            OwnProfileAction::Avatar,
            "Could not update your profile picture.",
            events,
            async move {
                let result = set_avatar(&client, source, metadata).await;
                if result.is_ok() {
                    poke.notify_one();
                }
                result
            },
        ));
    }

    pub fn remove_avatar(&mut self) {
        self.reap();
        let client = self.client.clone();
        let events = self.events.clone();
        let poke = self.sync_poke.clone();
        self.tasks.spawn(run_guarded_own_profile_action(
            "people::remove_avatar",
            OwnProfileAction::RemoveAvatar,
            "Could not remove your profile picture.",
            events,
            async move {
                let result = remove_avatar(&client).await;
                if result.is_ok() {
                    poke.notify_one();
                }
                result
            },
        ));
    }

    pub fn stop(mut self) {
        self.sync_task.abort();
        self.tasks.abort_all();
    }

    fn reap(&mut self) {
        while self.tasks.try_join_next().is_some() {}
    }
}

impl Drop for People {
    fn drop(&mut self) {
        self.sync_task.abort();
        self.tasks.abort_all();
    }
}

/// Panic-guarded wrapper for `People::fetch_user_profile`.
async fn run_guarded_profile_fetch(
    request: u64,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<Box<UserProfile>, String>>,
) {
    let events_fail = events.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "people::fetch_user_profile",
        async move {
            let result = work.await;
            let _ = events.send(MatrixEvent::UserProfile { request, result });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::UserProfile {
                request,
                result: Err("Could not load that profile.".to_owned()),
            });
        },
    )
    .await;
}

/// Panic-guarded wrapper for own-profile mutations.
async fn run_guarded_own_profile_action(
    label: &'static str,
    what: OwnProfileAction,
    panic_error: &'static str,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<(), String>>,
) {
    let events_fail = events.clone();
    let what_fail = what.clone();
    crate::reply_guard::run_or_reply_on_panic(
        label,
        async move {
            let result = work.await;
            let _ = events.send(MatrixEvent::OwnProfileResult { what, result });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::OwnProfileResult {
                what: what_fail,
                result: Err(panic_error.to_owned()),
            });
        },
    )
    .await;
}

/// Reads the live global account profile and current synced per-room display names.
pub(super) async fn load_own_profile(
    client: &Client,
    left: &LeftRooms,
    own_room_names: &OwnRoomNames,
) -> OwnProfile {
    let mut display_name = None;
    let mut avatar = None;
    match rt::timeout(PROFILE_TIMEOUT, client.account().fetch_user_profile()).await {
        Ok(Ok(profile)) => {
            (display_name, avatar) = extract_profile(&profile);
        }
        Ok(Err(_)) => tracing::debug!("could not fetch own profile"),
        Err(_) => tracing::debug!("timed out fetching own profile"),
    }

    if display_name.is_none()
        && avatar.is_none()
        && let Ok(cached_name) = client.account().get_display_name().await
    {
        display_name = clean_name(cached_name.as_deref());
        if let Ok(Some(cached_avatar)) = client.account().get_avatar_url().await {
            avatar = safety::safe_mxc(&cached_avatar);
        }
    }

    let mut room_names = BTreeMap::new();
    if let Some(own) = client.user_id() {
        for room in client.rooms() {
            // Not a room left here, which can look joined while it is not (see
            // `super::left`).
            if room.state() != RoomState::Joined || left.gone(&room) {
                continue;
            }
            let rid = room.room_id().to_string();
            if let Some(cached) = own_room_names.get(&rid) {
                room_names.insert(rid, cached);
            } else if let Ok(Some(member)) = room.get_member_no_sync(own).await {
                room_names.insert(rid, clean_name(member.display_name()));
            }
        }
    }

    OwnProfile {
        display_name,
        avatar,
        room_names,
    }
}

async fn fetch_user_profile(
    client: &Client,
    left: &LeftRooms,
    user_id: &str,
    room_id: Option<&str>,
    own_room_names: &OwnRoomNames,
    cooldown: &MemberSyncCooldown,
    shared_checks: &SharedRoomChecks,
) -> Result<UserProfile, String> {
    let parsed =
        UserId::parse(user_id).map_err(|_| "That is not a valid Matrix user ID.".to_owned())?;
    let own_user = client.user_id().map(ToOwned::to_owned);
    let own = own_user.as_deref() == Some(&*parsed);

    let ctx_asked_at = Instant::now();
    let account = client.account();
    let profile_fut = rt::timeout(PROFILE_TIMEOUT, account.fetch_user_profile_of(&parsed));
    let verify_fut = lookup_verify_status(client, &parsed);
    let now_fut = async {
        let room = resolve_room(client, room_id?).ok()?;
        let joined = room.state() == RoomState::Joined && !left.gone(&room);
        if !joined {
            return None;
        }
        Some(member_on_server(&room, &parsed).await)
    };
    // (It leaves out the room they are looked up in: that one is asked for here.)
    let shared_fut = collect_shared_rooms(client, left, &parsed, room_id, cooldown, shared_checks);
    let (profile_res, (verify, identity), now, shared) =
        tokio::join!(profile_fut, verify_fut, now_fut, shared_fut);
    let now = now.unwrap_or_default();

    let mut display_name: Option<String> = None;
    let mut avatar: Option<String> = None;
    let mut remote_err: Option<String> = None;

    match profile_res {
        Ok(Ok(profile)) => {
            (display_name, avatar) = extract_profile(&profile);
        }
        Ok(Err(err)) => {
            tracing::debug!("user profile lookup failed");
            remote_err = Some(profile_error(&err));
        }
        Err(_) => {
            remote_err = Some("Profile lookup timed out.".to_owned());
        }
    }

    let ctx = match (room_id, own_user.as_deref()) {
        (Some(rid), Some(_)) => {
            let door = &cooldown.door;
            context_room_info(client, left, rid, &parsed, now, own_room_names, door).await
        }
        _ => ContextRoomInfo::default(),
    };

    let not_in_context = matches!(ctx.checked_membership, Some(MembershipCheck::NotMember));
    if let (Some(rid), Some(status)) = (room_id, ctx.checked_membership) {
        cooldown.clear(rid);
        shared_checks.record(
            rid.to_owned(),
            parsed.as_str().to_owned(),
            status,
            ctx_asked_at,
            Instant::now(),
        );
    }

    let mut shared_rooms = shared.rooms;
    if not_in_context {
        shared_rooms.retain(|room| room_id != Some(room.room_id.as_str()));
    }
    let shared_rooms_incomplete = shared.incomplete | ctx.shared_check_failed;
    if let Some(ctx_shared) = ctx.shared_room
        && !shared_rooms.iter().any(|r| r.room_id == ctx_shared.room_id)
    {
        shared_rooms.push(ctx_shared);
        sort_shared_rooms(&mut shared_rooms);
    }

    // If remote profile lacked name/avatar, fall back to member profile in context room or shared room.
    if display_name.is_none() {
        display_name = ctx.name_fallback.or(shared.member_name);
    }
    if avatar.is_none() {
        avatar = ctx.avatar_fallback.or(shared.member_avatar);
    }
    if display_name.is_none() || avatar.is_none() {
        let (fallback_name, fallback_avatar) =
            find_member_profile(client, left, shared_checks, &parsed, room_id).await;
        if display_name.is_none() {
            display_name = fallback_name;
        }
        if avatar.is_none() {
            avatar = fallback_avatar;
        }
    }
    if display_name.is_none()
        && let Some(member) = ctx.member.member()
        && !is_blank(&member.name)
    {
        display_name = Some(member.name.clone());
    }

    if let Some(err) = &remote_err
        && display_name.is_none()
        && avatar.is_none()
        && ctx.member.member().is_none()
        && shared_rooms.is_empty()
        && matches!(verify, UserVerifyStatus::NoKeys | UserVerifyStatus::Unknown)
    {
        return Err(err.clone());
    }

    Ok(UserProfile {
        user_id: sanitize_line(parsed.as_str()),
        display_name,
        avatar,
        verify,
        identity,
        shared_rooms,
        shared_rooms_incomplete,
        room_member: ctx.member,
        room_name: ctx.room_name,
        permissions_pending: ctx.permissions_pending,
        own_is_creator: ctx.own_is_creator,
        own_power_level: ctx.own_power_level,
        admin_count: ctx.admin_count,
        own,
        note: remote_err,
    })
}

#[derive(Default)]
struct ContextRoomInfo {
    member: Membership,
    room_name: Option<String>,
    permissions_pending: bool,
    own_is_creator: bool,
    own_power_level: i64,
    admin_count: usize,
    shared_room: Option<UserSharedRoom>,
    shared_check_failed: bool,
    checked_membership: Option<MembershipCheck>,
    name_fallback: Option<String>,
    avatar_fallback: Option<String>,
}

struct ResolvedMember {
    membership: MembershipState,
    display_name: String,
    raw_display_name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Default)]
enum SingleMemberFetch {
    Found(ResolvedMember),
    NotFound,
    #[default]
    Failed,
}

/// What the server said of a person in a room when it was asked, as far as it did.
#[derive(Default)]
struct OnServer {
    member: SingleMemberFetch,
    levels: Option<RoomPowerLevels>,
}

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

struct SharedRoomsResult {
    rooms: Vec<UserSharedRoom>,
    incomplete: bool,
    member_name: Option<String>,
    member_avatar: Option<String>,
}

fn member_from_local(member: &matrix_sdk::room::RoomMember) -> ResolvedMember {
    ResolvedMember {
        membership: member.membership().clone(),
        display_name: member.name().to_owned(),
        raw_display_name: clean_name(member.display_name()),
        avatar_url: member.avatar_url().and_then(safety::safe_mxc),
    }
}

async fn fetch_single_member_state(room: &Room, target: &UserId) -> SingleMemberFetch {
    let content = match on_server::member(room, target, KEYS_TIMEOUT).await {
        Ok(content) => content.deserialize(),
        Err(NoState::NotThere(_)) => return SingleMemberFetch::NotFound,
        Err(NoState::Failed(_) | NoState::Late) => return SingleMemberFetch::Failed,
    };
    let Ok(content) = content else {
        return SingleMemberFetch::Failed;
    };
    let raw_display_name = clean_name(content.displayname.as_deref());
    let display_name = raw_display_name
        .clone()
        .unwrap_or_else(|| target.localpart().to_owned());
    let avatar_url = content.avatar_url.as_deref().and_then(safety::safe_mxc);
    SingleMemberFetch::Found(ResolvedMember {
        membership: content.membership,
        display_name,
        raw_display_name,
        avatar_url,
    })
}

/// What `target` is in `room` now. The store cannot be asked for that: a server may tell of
/// the members who change in the timeline only (continuwuity does), and the SDK leaves the
/// member it has as it was (see [`super::late_members`]). Somebody just removed would stay a
/// member here. The power levels go along, since a step may have changed them a moment ago.
async fn member_on_server(room: &Room, target: &UserId) -> OnServer {
    let (member, levels, made) = tokio::join!(
        fetch_single_member_state(room, target),
        on_server::state(room, StateEventType::RoomPowerLevels, "", KEYS_TIMEOUT),
        Made::of(room, KEYS_TIMEOUT),
    );
    let levels = || {
        let content = levels.ok()?.deserialize_as_unchecked().ok()?;
        Some(made?.levels(content))
    };
    OnServer {
        member,
        levels: levels(),
    }
}

/// The same where the server did not say it: from the store, or from the whole list of a small
/// room whose members are not there yet. And whether nobody could say it.
async fn resolve_context_member(
    room: &Room,
    target: &UserId,
    door: &Door,
) -> (Option<ResolvedMember>, bool) {
    if let Ok(Some(member)) = room.get_member_no_sync(target).await {
        return (Some(member_from_local(&member)), false);
    }
    if room.state() != RoomState::Joined {
        return (None, false);
    }
    if !room.are_members_synced() {
        let joined = room.joined_members_count();
        let count = joined.saturating_add(room.invited_members_count());
        if joined > 0 && count <= SHARED_ROOM_MAX_MEMBERS {
            return match member_from_list(room, target, door).await {
                Ok(member) => (member.as_ref().map(member_from_local), false),
                Err(_) => (None, true),
            };
        }
    }
    (None, true)
}

/// `target` in `room`, by its whole list, which is loaded if it is not there. `None`: they are not
/// on it.
async fn member_from_list(
    room: &Room,
    target: &UserId,
    door: &Door,
) -> Result<Option<matrix_sdk::room::RoomMember>, Unsaid> {
    door.load_members(room, KEYS_TIMEOUT).await?;
    let member = room.get_member_no_sync(target).await;
    member.map_err(Unsaid::Failed)
}

async fn build_shared_room(room: &Room, state: RoomState) -> UserSharedRoom {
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

fn sort_shared_rooms(rooms: &mut [UserSharedRoom]) {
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

async fn context_room_info(
    client: &Client,
    left: &LeftRooms,
    room_id: &str,
    target: &UserId,
    now: OnServer,
    own_room_names: &OwnRoomNames,
    door: &Door,
) -> ContextRoomInfo {
    let Ok(room) = resolve_room(client, room_id) else {
        return ContextRoomInfo::default();
    };
    let own = room.own_user_id();
    let rname = room_name(&room).await;
    // A room left here can look joined while it is not (see `super::left`).
    let state = if left.gone(&room) {
        RoomState::Left
    } else {
        room.state()
    };
    if !matches!(state, RoomState::Joined | RoomState::Invited) {
        return ContextRoomInfo {
            member: Membership::Gone,
            room_name: Some(rname),
            ..ContextRoomInfo::default()
        };
    }
    let can_remember = state == RoomState::Joined && !room.is_space();
    let (resolved, failed) = match now.member {
        SingleMemberFetch::Found(member) => (Some(member), false),
        SingleMemberFetch::NotFound => (None, false),
        SingleMemberFetch::Failed => resolve_context_member(&room, target, door).await,
    };
    let Some(resolved) = resolved else {
        return ContextRoomInfo {
            member: match failed {
                true => Membership::Unknown,
                false => Membership::Gone,
            },
            room_name: Some(rname),
            shared_check_failed: failed && can_remember,
            checked_membership: (can_remember && !failed).then_some(MembershipCheck::NotMember),
            ..ContextRoomInfo::default()
        };
    };
    let Some(status) = member_status(resolved.membership.clone()) else {
        return ContextRoomInfo {
            member: Membership::Gone,
            room_name: Some(rname),
            checked_membership: can_remember.then_some(MembershipCheck::NotMember),
            ..ContextRoomInfo::default()
        };
    };
    let levels = match now.levels {
        None if state == RoomState::Joined => room.power_levels().await.ok(),
        levels => levels,
    };
    let permissions_pending = state == RoomState::Joined && levels.is_none();
    let own_pl = levels.as_ref().map(|l| l.for_user(own));
    let own_is_creator = matches!(own_pl, Some(UserPowerLevel::Infinite));
    let own_power_level = own_pl.map_or(0, numeric_level);
    // The admins beside `target`, whom the store may have as they were.
    let mut admin_count = if let Some(ref lvls) = levels {
        room.members_no_sync(RoomMemberships::JOIN)
            .await
            .map(|joined| {
                joined
                    .iter()
                    .filter(|m| m.user_id() != target)
                    .filter(|m| member_role(lvls.for_user(m.user_id())) >= MemberRole::Admin)
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };
    let mut info = build_member(target, &resolved.display_name, status, levels.as_ref(), own);
    if matches!(resolved.membership, MembershipState::Join) && info.role >= MemberRole::Admin {
        admin_count = admin_count.saturating_add(1);
    }
    let mut name_fallback = resolved.raw_display_name;
    if target == own
        && let Some(cached) = own_room_names.get(room_id)
    {
        info.name = cached.clone().unwrap_or_else(|| own.localpart().to_owned());
        name_fallback = cached;
    }
    let is_member = matches!(
        resolved.membership,
        MembershipState::Join | MembershipState::Invite
    );
    let shared_room = if is_member && !room.is_space() {
        Some(build_shared_room(&room, state).await)
    } else {
        None
    };
    let checked_membership = can_remember.then(|| {
        if is_member {
            MembershipCheck::Member {
                display_name: name_fallback.clone(),
                avatar: resolved.avatar_url.clone(),
            }
        } else {
            MembershipCheck::NotMember
        }
    });
    ContextRoomInfo {
        member: Membership::Member(info),
        room_name: Some(rname),
        permissions_pending,
        own_is_creator,
        own_power_level,
        admin_count,
        shared_room,
        shared_check_failed: false,
        checked_membership,
        name_fallback,
        avatar_fallback: resolved.avatar_url,
    }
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
async fn collect_shared_rooms(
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
        // `super::left`).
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

/// What somebody is called in a room, and their picture there, as the store has it: in
/// `preferred_room`, where they may have left, or in one that they are in.
async fn find_member_profile(
    client: &Client,
    left: &LeftRooms,
    checks: &SharedRoomChecks,
    target: &UserId,
    preferred_room: Option<&str>,
) -> (Option<String>, Option<String>) {
    fn consider(
        name: &mut Option<String>,
        avatar: &mut Option<String>,
        member: &matrix_sdk::room::RoomMember,
    ) -> bool {
        if name.is_none() {
            *name = clean_name(member.display_name());
        }
        if avatar.is_none() {
            *avatar = member.avatar_url().and_then(safety::safe_mxc);
        }
        name.is_some() && avatar.is_some()
    }

    let mut name: Option<String> = None;
    let mut avatar: Option<String> = None;
    // Rooms left here can look joined while they are not (see `super::left`); what
    // is known of them is stale.
    if let Some(rid) = preferred_room
        && let Ok(room) = resolve_room(client, rid)
        && !left.gone(&room)
        && let Ok(Some(member)) = room.get_member_no_sync(target).await
        && consider(&mut name, &mut avatar, &member)
    {
        return (name, avatar);
    }
    let now = Instant::now();
    for room in client.rooms() {
        if !matches!(room.state(), RoomState::Joined | RoomState::Invited) || left.gone(&room) {
            continue;
        }
        // (The server may have said that they have left before the store knows.)
        let said = checks.get(room.room_id().as_str(), target.as_str(), now);
        if matches!(said, Some(MembershipCheck::NotMember)) {
            continue;
        }
        if let Ok(Some(member)) = room.get_member_no_sync(target).await
            && !matches!(
                *member.membership(),
                MembershipState::Leave | MembershipState::Ban
            )
            && consider(&mut name, &mut avatar, &member)
        {
            return (name, avatar);
        }
    }
    (name, avatar)
}

#[cfg(test)]
async fn find_member_avatar(
    client: &Client,
    left: &LeftRooms,
    checks: &SharedRoomChecks,
    target: &UserId,
    preferred_room: Option<&str>,
) -> Option<String> {
    find_member_profile(client, left, checks, target, preferred_room)
        .await
        .1
}

/// How the person stands, and with which identity.
pub(super) async fn lookup_verify_status(
    client: &Client,
    target: &UserId,
) -> (UserVerifyStatus, Option<IdentityKey>) {
    let enc = client.encryption();
    let existing = match enc.get_user_identity(target).await {
        Ok(Some(identity)) => Some(identity),
        Ok(None) => rt::timeout(KEYS_TIMEOUT, enc.request_user_identity(target))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten(),
        Err(_) => return (UserVerifyStatus::Unknown, None),
    };
    let Some(identity) = existing else {
        return (UserVerifyStatus::NoKeys, None);
    };
    let changed = super::identity::changed_unaccepted(client, target).await;
    let status = if identity.has_verification_violation() {
        if changed == Some(false) {
            UserVerifyStatus::Lapsed
        } else {
            UserVerifyStatus::Violation
        }
    } else if identity.is_verified() {
        UserVerifyStatus::Verified
    } else if changed == Some(true) {
        UserVerifyStatus::Changed
    } else {
        UserVerifyStatus::Unverified
    };
    (status, super::identity::key_of(identity.master_key()))
}

pub(super) async fn set_display_name(client: &Client, name: Option<String>) -> Result<(), String> {
    let cleaned = clean_name(name.as_deref());
    changed(
        requests::STEP,
        "update your display name",
        "your display name was changed",
        client.account().set_display_name(cleaned.as_deref()),
    )
    .await
}

/// Reads and validates an image, a local file or bytes in memory, for either an account
/// or room avatar upload.
pub(super) async fn prepare_avatar_upload(
    client: &Client,
    source: Source,
    metadata: Metadata,
) -> Result<(mime::Mime, Vec<u8>), String> {
    let limit = rt::timeout(
        Duration::from_secs(5),
        client.load_or_fetch_max_upload_size(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(Into::into);
    let owned_path = match source {
        Source::Path(path) => path,
        // Checked by `App` before it was sent, and again here as a path is: the
        // header only (the small version a file to send gets would go unused).
        Source::Bytes { name, data, .. } => {
            let name = upload::bytes_name(&name);
            let mime = upload::avatar_type(&name, &data, limit)?
                .parse()
                .map_err(|_| format!("{name} has an unsupported image type"))?;
            let bytes = data.to_vec();
            let bytes = match metadata {
                Metadata::Keep => bytes,
                Metadata::Remove => cleaned_avatar(name, bytes).await?,
            };
            return Ok((mime, bytes));
        }
        Source::Picked(file) => return Err(upload::too_large_for_a_picture(&file)),
    };
    #[cfg(not(target_family = "wasm"))]
    let prepared = crate::user_fs::run_user_path_read_progress(
        owned_path.clone(),
        crate::user_fs::ReadBounds::for_avatar(),
        move |progress| {
            upload::prepare_with_progress(
                &owned_path,
                metadata,
                limit,
                || progress.opened(),
                |n| progress.bytes(n),
                || progress.decoding(),
            )
        },
    )
    .await
    .map_err(|err| err.picture_message().to_owned())?
    .map_err(upload::NotReady::told)?;
    // The browser has the page's thread only: the work is done in place.
    #[cfg(target_family = "wasm")]
    let prepared = upload::prepare(&owned_path, metadata, limit).map_err(upload::NotReady::told)?;
    if prepared.picture.is_none() {
        return Err(format!("{} is not a readable image", prepared.name));
    }
    let mime: mime::Mime = prepared
        .mime
        .parse()
        .map_err(|_| format!("{} has an unsupported image type", prepared.name))?;
    if mime.type_() != mime::IMAGE {
        return Err(format!("{} is not a supported image", prepared.name));
    }
    Ok((mime, prepared.bytes))
}

/// The picture `bytes`, called `name`, without its metadata; or why it cannot be sent, as a
/// sentence for the user. Natively on a thread that may take its time; the browser has the
/// page's only.
async fn cleaned_avatar(name: String, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    #[cfg(not(target_family = "wasm"))]
    let (name, cleaned) = tokio::task::spawn_blocking(move || {
        let cleaned = picture_metadata::clean(&name, None, bytes);
        (name, cleaned)
    })
    .await
    .map_err(|err| {
        tracing::warn!(why = %crate::logsafe::kind(&err), "preparing an avatar failed");
        "Could not read the picture".to_owned()
    })?;
    #[cfg(target_family = "wasm")]
    let cleaned = picture_metadata::clean(&name, None, bytes);
    cleaned.map_err(|picture_metadata::CannotClean| upload::NotReady::Metadata(name).told())
}

pub(super) async fn set_avatar(
    client: &Client,
    source: Source,
    metadata: Metadata,
) -> Result<(), String> {
    let (mime, bytes) = prepare_avatar_upload(client, source, metadata).await?;
    // (The SDK makes it the account's picture, too.)
    changed(
        UPLOAD_TIMEOUT,
        "update your avatar",
        "your avatar was changed",
        client.account().upload_avatar(&mime, bytes),
    )
    .await
}

pub(super) async fn remove_avatar(client: &Client) -> Result<(), String> {
    changed(
        requests::STEP,
        "remove your avatar",
        "your avatar was removed",
        client.account().set_avatar_url(None),
    )
    .await
}

pub(super) async fn set_room_display_name(
    client: &Client,
    room_id: &str,
    name: Option<String>,
) -> Result<Option<String>, Failed> {
    const WHAT: &str = "update your name in this room";
    let room = resolve_room(client, room_id)?;
    let target_name = match clean_name(name.as_deref()) {
        Some(custom) => Some(custom),
        // Clearing a per-room name restores the account's global display name.
        None => {
            let global = rt::timeout(requests::STEP, client.account().get_display_name())
                .await
                .map_err(|_| requests::late(WHAT))?;
            match global {
                Ok(global) => clean_name(global.as_deref()),
                // The account has none.
                Err(err) if err.client_api_error_kind() == Some(&ErrorKind::NotFound) => None,
                // (Asked for only: nothing was changed.)
                Err(err) => return Err(failed(WHAT, &err).could_not().into()),
            }
        }
    };
    // Our member event as the server has it now, not as the local store does: the store may not
    // hold it yet (a room just created or joined, before sync brings its state; the SDK's
    // `set_own_member_display_name` then fails with "Local cache doesn't contain all necessary
    // data"), or may be behind (an avatar changed on another device would be put back).
    let own = room.own_user_id().to_owned();
    let content = on_server::member(&room, &own, requests::STEP)
        .await
        .map_err(|no| no.told(WHAT))?;
    let mut content = content
        .deserialize()
        .map_err(|err| failed(WHAT, &err.into()))?;
    // Sent back, it would also change our membership: only while we are in the room.
    if content.membership != MembershipState::Join {
        return Err("Could not update your name in this room: you are not in it.".into());
    }
    // The profile stays (avatar and the like); what belongs to the join itself does not: who
    // authorised it (a restricted room), a third-party invite, the join's reason.
    content.join_authorized_via_users_server = None;
    content.third_party_invite = None;
    content.reason = None;
    content.displayname = target_name.clone();
    room.send_state_event_for_key(&own, content)
        .await
        .map(|_| target_name)
        .map_err(|err| failed(WHAT, &err))
}

/// Reads the room's current synced own display name so timeline items never stay stale.
pub(super) async fn room_own_display_name(
    room: &Room,
    own_room_names: &OwnRoomNames,
) -> Option<String> {
    let own = room.own_user_id();
    if let Some(cached) = own_room_names.get(room.room_id().as_str()) {
        return Some(cached.unwrap_or_else(|| own.localpart().to_owned()));
    }
    let member = room.get_member_no_sync(own).await.ok()??;
    Some(clean_name(member.display_name()).unwrap_or_else(|| own.localpart().to_owned()))
}

async fn room_name(room: &Room) -> String {
    let clean = sanitize_line(&super::names::room_name(room).await);
    if clean.is_empty() {
        room.room_id().to_string()
    } else {
        clean
    }
}

fn member_status(state: MembershipState) -> Option<MemberStatus> {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma MembershipState"
    )]
    match state {
        MembershipState::Join => Some(MemberStatus::Joined),
        MembershipState::Invite => Some(MemberStatus::Invited),
        MembershipState::Ban => Some(MemberStatus::Banned),
        _ => None,
    }
}

fn extract_profile(profile: &get_profile::v3::Response) -> (Option<String>, Option<String>) {
    let name = profile.get_static::<DisplayName>().ok().flatten();
    let avatar = profile.get_static::<AvatarUrl>().ok().flatten();
    (
        clean_name(name.as_deref()),
        avatar.as_deref().and_then(safety::safe_mxc),
    )
}

fn clean_name(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let clean = sanitize_line(raw).trim().to_owned();
    (!is_blank(&clean)).then_some(clean)
}

fn profile_error(err: &matrix_sdk::Error) -> String {
    match err.client_api_error_kind() {
        Some(ErrorKind::NotFound) => "User not found.".to_owned(),
        Some(ErrorKind::Forbidden) => "This server does not share that profile.".to_owned(),
        _ => failed("look up that user", err).could_not(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::matrix::left::testing::{BOB, BOB_PICTURE, Server};
    use crate::matrix::spaces::fake::{self, Reply};
    use matrix_sdk::ruma::events::room::member::RoomMemberEventContent;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    #[tokio::test]
    async fn a_room_left_here_is_not_a_room_shared_with_anyone() {
        let room = room_id!("!gone:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let bob = <&UserId>::try_from(BOB).unwrap();
        let door = Door::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let names = OwnRoomNames::default();
        let left = LeftRooms::default();
        let shared = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
        assert_eq!(shared.rooms.len(), 1);
        let (name, avatar) = find_member_profile(&client, &left, &checks, bob, None).await;
        assert_eq!(name.as_deref(), Some("bob"));
        assert_eq!(avatar.as_deref(), Some(BOB_PICTURE));
        assert_eq!(
            find_member_avatar(&client, &left, &checks, bob, None)
                .await
                .as_deref(),
            Some(BOB_PICTURE)
        );
        let in_room = find_member_avatar(&client, &left, &checks, bob, Some(room.as_str())).await;
        assert_eq!(in_room.as_deref(), Some(BOB_PICTURE));
        let own = load_own_profile(&client, &left, &names).await;
        assert!(own.room_names.contains_key(room.as_str()));
        let now = OnServer::default();
        let context =
            context_room_info(&client, &left, room.as_str(), bob, now, &names, &door).await;
        assert!(context.shared_room.is_some());

        left.mark(room);
        let shared = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
        assert!(shared.rooms.is_empty());
        assert!(!shared.incomplete, "nothing left to ask about either");
        assert_eq!(
            find_member_profile(&client, &left, &checks, bob, None).await,
            (None, None)
        );
        assert_eq!(
            find_member_avatar(&client, &left, &checks, bob, None).await,
            None
        );
        let in_room = find_member_avatar(&client, &left, &checks, bob, Some(room.as_str())).await;
        assert_eq!(in_room, None);
        let own = load_own_profile(&client, &left, &names).await;
        assert!(own.room_names.is_empty());
        let now = OnServer::default();
        let context =
            context_room_info(&client, &left, room.as_str(), bob, now, &names, &door).await;
        assert!(context.shared_room.is_none() && context.member == Membership::Gone);
    }

    const ROOM: &str = "!room:localhost";

    fn error(status: u16, code: &str, text: &str) -> Reply {
        let body = json!({ "errcode": code, "error": text });
        Reply::Status(status, body.to_string())
    }

    /// Whether `request` asks for somebody's membership in [`ROOM`].
    fn asks_for_a_member(request: &fake::Request) -> bool {
        request.method == "GET"
            && request
                .path
                .contains(&format!("/rooms/{ROOM}/state/m.room.member/"))
    }

    /// A server with [`ROOM`], which says `answer` to every question for a member of it.
    async fn saying_of_members(answer: Reply) -> fake::Server {
        fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, Vec::new()) } }),
            Box::new(move |request| asks_for_a_member(request).then(|| answer.clone())),
        )
        .await
    }

    #[tokio::test]
    async fn a_person_who_never_was_in_a_room_is_told_from_one_the_server_says_nothing_of() {
        let bob = <&UserId>::try_from(BOB).unwrap();
        for (answer, expected) in [
            (
                Reply::Json(r#"{"membership":"join","displayname":"Bobby"}"#.into()),
                "Bobby",
            ),
            (Reply::Json(r#"{"membership":"leave"}"#.into()), "bob"),
            (error(404, "M_NOT_FOUND", "Event not found."), "not there"),
            (error(404, "M_UNRECOGNIZED", "What?"), "not known"),
            (error(403, "M_FORBIDDEN", "Not yours."), "not known"),
            (Reply::Status(404, "gone fishing".into()), "not known"),
            (Reply::Json("{}".into()), "not known"),
            (
                Reply::Json(r#"{"membership":"join","displayname":7}"#.into()),
                "not known",
            ),
        ] {
            let server = saying_of_members(answer).await;
            let client = fake::client(&server).await;
            let room = resolve_room(&client, ROOM).unwrap();
            let said = match fetch_single_member_state(&room, bob).await {
                SingleMemberFetch::Found(member) => member.display_name,
                SingleMemberFetch::NotFound => "not there".to_owned(),
                SingleMemberFetch::Failed => "not known".to_owned(),
            };
            assert_eq!(said, expected);
            let asked = server.requests();
            let asked = asked.iter().filter(|r| asks_for_a_member(r)).count();
            assert_eq!(asked, 1);
        }
    }

    /// Our name in the room, changed; or what a user is told whose change this was.
    async fn named(client: &Client, name: Option<&str>) -> Result<Option<String>, String> {
        let changed = set_room_display_name(client, ROOM, name.map(str::to_owned)).await;
        changed.map_err(|err| err.or_done("your name was changed"))
    }

    #[tokio::test]
    async fn a_name_in_a_room_changes_nothing_else_of_our_membership() {
        let server = saying_of_members(Reply::Json(
            json!({
                "membership": "join",
                "displayname": "Alice",
                "avatar_url": "mxc://localhost/picture",
                "reason": "for the cheese",
                "join_authorised_via_users_server": BOB,
            })
            .to_string(),
        ))
        .await;
        let client = fake::client(&server).await;
        let applied = named(&client, Some("Al")).await;
        assert_eq!(applied, Ok(Some("Al".to_owned())));
        assert_eq!(
            server.sent_state(ROOM),
            [(
                "m.room.member".to_owned(),
                fake::ME.to_owned(),
                json!({
                    "membership": "join",
                    "displayname": "Al",
                    "avatar_url": "mxc://localhost/picture",
                })
            )]
        );
    }

    #[tokio::test]
    async fn a_name_in_a_room_is_not_sent_without_our_membership_from_the_server() {
        const COULD_NOT: &str = "Could not update your name in this room: ";
        for (answer, why) in [
            (
                error(404, "M_NOT_FOUND", "Event not found."),
                "not found (Event not found.)",
            ),
            (
                error(403, "M_FORBIDDEN", "Not yours."),
                "not allowed (Not yours.)",
            ),
            (
                Reply::Json(r#"{"membership":"leave"}"#.into()),
                "you are not in it.",
            ),
            // The parser's own words follow.
            (Reply::Json(r#"{"membership":7}"#.into()), "invalid type"),
        ] {
            let server = saying_of_members(answer).await;
            let client = fake::client(&server).await;
            let said = named(&client, Some("Al")).await.unwrap_err();
            let said = said.strip_prefix(COULD_NOT).unwrap();
            assert!(said.starts_with(why), "{said}");
            assert!(server.sent_state(ROOM).is_empty());
        }
    }

    #[tokio::test]
    async fn a_name_in_a_room_is_given_up_when_the_server_does_not_answer() {
        use crate::matrix::requests::{STEP, TOO_SLOW};

        let server = saying_of_members(Reply::Never).await;
        let client = fake::waiting_client(&server).await;
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let began = tokio::time::Instant::now();
        let result = tokio::time::timeout(STEP * 10, named(&client, Some("Al")))
            .await
            .expect("waited for ever");
        assert_eq!(
            result,
            Err(format!(
                "Could not update your name in this room: {TOO_SLOW}"
            ))
        );
        assert!(began.elapsed() < STEP + Duration::from_secs(1));
        assert!(server.sent_state(ROOM).is_empty());
    }

    #[tokio::test]
    async fn the_name_to_go_back_to_is_not_waited_for_for_ever() {
        use crate::matrix::requests::{STEP, TOO_SLOW};

        // Clearing a name in a room asks for the account's own first.
        let server = fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(|request| {
                if request.path.contains("/profile/") {
                    return Some(Reply::Never);
                }
                let member = || Reply::Json(r#"{"membership":"join","displayname":"Al"}"#.into());
                asks_for_a_member(request).then(member)
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        tokio::time::pause();
        let began = tokio::time::Instant::now();
        let result = tokio::time::timeout(STEP * 10, named(&client, None))
            .await
            .expect("waited for ever");
        assert_eq!(
            result,
            Err(format!(
                "Could not update your name in this room: {TOO_SLOW}"
            ))
        );
        assert!(began.elapsed() < STEP + Duration::from_secs(1));
        assert!(server.sent_state(ROOM).is_empty());
    }

    /// Clearing a name in a room puts the account's own there. Where nobody says which that is,
    /// the name stays; an account without one leaves none.
    #[tokio::test]
    async fn a_name_in_a_room_is_cleared_only_when_the_accounts_own_is_known() {
        let own = |name: Option<&str>| {
            let mut content = json!({ "membership": "join" });
            if let Some(name) = name {
                content["displayname"] = json!(name);
            }
            content
        };
        let could_not = "Could not update your name in this room: not allowed (Not yours.)";
        for (answer, result, sent) in [
            (
                Reply::Json(r#"{"displayname":"Alice"}"#.into()),
                Ok(Some("Alice".to_owned())),
                Some(own(Some("Alice"))),
            ),
            (
                error(404, "M_NOT_FOUND", "No name."),
                Ok(None),
                Some(own(None)),
            ),
            (
                error(403, "M_FORBIDDEN", "Not yours."),
                Err(could_not.to_owned()),
                None,
            ),
        ] {
            let member = Reply::Json(r#"{"membership":"join","displayname":"Al"}"#.into());
            let server = fake::Server::answering(
                json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
                Box::new(move |request| {
                    if request.path.contains("/profile/") {
                        Some(answer.clone())
                    } else {
                        asks_for_a_member(request).then(|| member.clone())
                    }
                }),
            )
            .await;
            let client = fake::client(&server).await;
            assert_eq!(named(&client, None).await, result);
            let went: Vec<_> = server.sent_state(ROOM);
            let went: Vec<_> = went.into_iter().map(|(_, _, content)| content).collect();
            assert_eq!(went, Vec::from_iter(sent), "{result:?}");
        }
    }

    /// The own profile's name and picture are changed by requests that nothing else bounds in
    /// the browser.
    #[tokio::test]
    async fn a_change_of_the_own_profile_without_an_answer_is_told_as_not_known() {
        use std::pin::Pin;

        use crate::matrix::requests::{STEP, TOO_SLOW};

        type Changing<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;

        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let picture = || Source::Bytes {
            name: "me.png".to_owned(),
            mime: "image/png".to_owned(),
            data: png.as_slice().into(),
            video: None,
            small: None,
        };
        // Which request gets no answer, how long it may take, and what is told then.
        for (command, silent, most, done) in [
            ("name", "/profile/", STEP, "your display name was changed"),
            (
                "no name",
                "/profile/",
                STEP,
                "your display name was changed",
            ),
            (
                "picture",
                "/media/v3/upload",
                UPLOAD_TIMEOUT,
                "your avatar was changed",
            ),
            (
                "picture",
                "/profile/",
                UPLOAD_TIMEOUT,
                "your avatar was changed",
            ),
            ("no picture", "/profile/", STEP, "your avatar was removed"),
        ] {
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    if request.path.contains(silent) {
                        Some(Reply::Never)
                    } else if fake::asks_for_the_limit(request) {
                        Some(Reply::Json(fake::UPLOADS.into()))
                    } else {
                        let uri = r#"{"content_uri":"mxc://localhost/me"}"#;
                        let uploads = request.path.contains("/media/v3/upload");
                        uploads.then(|| Reply::Json(uri.into()))
                    }
                }),
            )
            .await;
            let client = fake::waiting_client(&server).await;
            let mut changing: Changing = match command {
                "name" => Box::pin(set_display_name(&client, Some("Al".into()))),
                "no name" => Box::pin(set_display_name(&client, None)),
                "picture" => Box::pin(set_avatar(&client, picture(), Metadata::Keep)),
                _ => Box::pin(remove_avatar(&client)),
            };
            let began = tokio::time::Instant::now();
            let asked = async {
                while !server.requests().iter().any(|r| r.path.contains(silent)) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                said = &mut changing => panic!("{command}: {said:?} before it asked"),
                asked = tokio::time::timeout(Duration::from_secs(20), asked) => {
                    asked.expect("it asks");
                }
            }
            // Nothing answers from here on: the clock goes straight to the next limit.
            tokio::time::pause();
            let said = tokio::time::timeout(most * 10, changing)
                .await
                .unwrap_or_else(|_| panic!("{command}: waited for ever"));
            let told = format!("It is not known whether {done}: {TOO_SLOW}");
            assert_eq!(said, Err(told), "{command}, {silent}");
            let took = began.elapsed();
            assert!(took < most + Duration::from_secs(21), "{command}: {took:?}");
            tokio::time::resume();
        }
    }

    /// The picture is uploaded, and then made the account's: which of the two was refused is
    /// not said.
    #[tokio::test]
    async fn a_picture_that_was_uploaded_and_refused_as_the_avatar_is_not_called_an_upload() {
        use crate::matrix::spaces::fake;

        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(|request| {
                let refused = r#"{"errcode":"M_FORBIDDEN","error":"no"}"#;
                if fake::asks_for_the_limit(request) {
                    Some(fake::Reply::Json(fake::UPLOADS.into()))
                } else if request.path.contains("/media/v3/upload") {
                    let uri = r#"{"content_uri":"mxc://localhost/me"}"#;
                    Some(fake::Reply::Json(uri.into()))
                } else {
                    let changes = request.path.contains("/profile/");
                    changes.then(|| fake::Reply::Status(403, refused.into()))
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let picture = Source::Bytes {
            name: "me.png".to_owned(),
            mime: "image/png".to_owned(),
            data: png.into_inner().as_slice().into(),
            video: None,
            small: None,
        };
        let refused = set_avatar(&client, picture, Metadata::Keep).await;
        let why = refused.unwrap_err();
        assert!(why.starts_with("Could not update your avatar: "), "{why}");
    }

    #[test]
    fn debug_impls_redact_private_profile_fields() {
        let secret_uid = "@secret_person:example.org";
        let secret_name = "Alice Secret Name";
        let secret_avatar = "mxc://example.org/secret-avatar-id";
        let secret_room = "Secret War Room";

        let own = OwnProfile {
            display_name: Some(secret_name.to_owned()),
            avatar: Some(secret_avatar.to_owned()),
            room_names: BTreeMap::from([(
                "!r1:example.org".to_owned(),
                Some(secret_name.to_owned()),
            )]),
        };
        let own_dbg = format!("{own:?}");
        assert!(!own_dbg.contains(secret_name));
        assert!(!own_dbg.contains(secret_avatar));
        assert!(!own_dbg.contains("!r1:example.org"));

        let shared = UserSharedRoom {
            room_id: "!r1:example.org".to_owned(),
            name: secret_room.to_owned(),
            direct: true,
            invited: false,
        };
        let shared_dbg = format!("{shared:?}");
        assert!(!shared_dbg.contains("!r1:example.org"));
        assert!(!shared_dbg.contains(secret_room));

        let user = UserProfile {
            user_id: secret_uid.to_owned(),
            display_name: Some(secret_name.to_owned()),
            avatar: Some(secret_avatar.to_owned()),
            verify: UserVerifyStatus::Verified,
            identity: Some(IdentityKey([213; 32])),
            shared_rooms: vec![shared],
            shared_rooms_incomplete: false,
            room_member: Membership::Member(RoomMember {
                user_id: secret_uid.to_owned(),
                name: secret_name.to_owned(),
                ..RoomMember::default()
            }),
            room_name: Some(secret_room.to_owned()),
            permissions_pending: true,
            own_is_creator: false,
            own_power_level: 0,
            admin_count: 0,
            own: false,
            note: Some("secret note".to_owned()),
        };
        let user_dbg = format!("{user:?}");
        assert!(!user_dbg.contains("213"));
        assert!(!user_dbg.contains(secret_uid));
        assert!(!user_dbg.contains(secret_name));
        assert!(!user_dbg.contains(secret_avatar));
        assert!(!user_dbg.contains(secret_room));
        assert!(!user_dbg.contains("secret note"));

        let check = MembershipCheck::Member {
            display_name: Some(secret_name.to_owned()),
            avatar: Some(secret_avatar.to_owned()),
        };
        let check_dbg = format!("{check:?}");
        assert!(!check_dbg.contains(secret_name));
        assert!(!check_dbg.contains(secret_avatar));
    }

    #[test]
    fn own_profile_effective_name_prefers_synced_room_entry_then_global_then_localpart() {
        let mut profile = OwnProfile {
            display_name: Some("Global Alice".to_owned()),
            avatar: None,
            room_names: BTreeMap::new(),
        };
        assert_eq!(
            profile.display_or_localpart(Some("!unseen:hs"), Some("@alice:hs")),
            Some("Global Alice".to_owned())
        );

        profile
            .room_names
            .insert("!work:hs".to_owned(), Some("Work Alice".to_owned()));
        assert_eq!(
            profile.display_or_localpart(Some("!work:hs"), Some("@alice:hs")),
            Some("Work Alice".to_owned())
        );

        profile.room_names.insert("!bare:hs".to_owned(), None);
        assert_eq!(
            profile.display_or_localpart(Some("!bare:hs"), Some("@alice:hs")),
            Some("alice".to_owned())
        );
    }

    #[test]
    fn clean_name_strips_controls_and_rejects_whitespace_only() {
        assert_eq!(clean_name(Some("  \n\t ")), None);
        assert_eq!(clean_name(Some("Alice\n\x07")), Some("Alice".to_owned()));
    }

    #[test]
    fn fallback_localpart_extracts_local_part_safely() {
        assert_eq!(fallback_localpart("@alice:example.org"), "alice");
        assert_eq!(fallback_localpart("plain"), "plain");
    }

    /// Takes a member event of `@alice:hs`, the signed-in user, in `!r:hs`.
    fn take(names: &OwnRoomNames, event: &serde_json::Value) -> bool {
        let raw =
            Raw::<SyncRoomMemberEvent>::from_json_string(event.to_string()).expect("raw event");
        names.apply(
            "!r:hs",
            own_member("@alice:hs", &raw).expect("an event of ours"),
        )
    }

    #[test]
    fn own_room_names_tracks_and_clears_synced_member_events() {
        let names = OwnRoomNames::default();
        assert_eq!(names.get("!r:hs"), None);

        let join_named = serde_json::json!({
            "type": "m.room.member",
            "event_id": "$ev1",
            "sender": "@alice:hs",
            "state_key": "@alice:hs",
            "origin_server_ts": 1000,
            "content": {
                "membership": "join",
                "displayname": "Room\n\x07 Alice  "
            }
        });
        assert!(take(&names, &join_named));
        assert_eq!(names.get("!r:hs"), Some(Some("Room  Alice".to_owned())));
        // The same again (a sync sends it along with the room again): no news.
        assert!(!take(&names, &join_named));
        // A new picture is, with the same name.
        let pictured = serde_json::json!({
            "type": "m.room.member",
            "event_id": "$ev1b",
            "sender": "@alice:hs",
            "state_key": "@alice:hs",
            "origin_server_ts": 1500,
            "content": {
                "membership": "join",
                "displayname": "Room\n\x07 Alice  ",
                "avatar_url": "mxc://hs/picture"
            }
        });
        assert!(take(&names, &pictured));
        assert!(!take(&names, &pictured));

        let join_bare = serde_json::json!({
            "type": "m.room.member",
            "event_id": "$ev2",
            "sender": "@alice:hs",
            "state_key": "@alice:hs",
            "origin_server_ts": 2000,
            "content": {
                "membership": "join",
                "displayname": "   "
            }
        });
        assert!(take(&names, &join_bare));
        assert_eq!(names.get("!r:hs"), Some(None));

        let leave = serde_json::json!({
            "type": "m.room.member",
            "event_id": "$ev3",
            "sender": "@alice:hs",
            "state_key": "@alice:hs",
            "origin_server_ts": 3000,
            "content": {
                "membership": "leave"
            }
        });
        assert!(take(&names, &leave));
        assert_eq!(names.get("!r:hs"), None);
        assert!(!take(&names, &leave));
    }

    const ALICE: &str = "@alice:hs";

    /// A member event of `user`, joined under `name` (none: no name).
    fn member(user: &str, event_id: &str, name: Option<&str>) -> serde_json::Value {
        let mut content = serde_json::json!({ "membership": "join" });
        if let Some(name) = name {
            content["displayname"] = name.into();
        }
        serde_json::json!({
            "type": "m.room.member",
            "event_id": event_id,
            "sender": user,
            "state_key": user,
            "origin_server_ts": 1000,
            "content": content,
        })
    }

    fn in_state(event: &serde_json::Value) -> Raw<matrix_sdk::ruma::events::AnySyncStateEvent> {
        Raw::from_json_string(event.to_string()).expect("raw state event")
    }

    fn in_timeline(event: &serde_json::Value) -> TimelineEvent {
        TimelineEvent::from_plaintext(Raw::from_json_string(event.to_string()).expect("raw event"))
    }

    /// Our name in `!r:hs` after a response with this state and timeline, starting from
    /// "Before".
    fn name_after(state: SyncState, timeline: &[serde_json::Value]) -> Option<Option<String>> {
        let names = OwnRoomNames::default();
        names.set("!r:hs", Some("Before".to_owned()));
        let timeline: Vec<_> = timeline.iter().map(in_timeline).collect();
        if let Some(member) = own_member_in_response(ALICE, &state, &timeline) {
            names.apply("!r:hs", member);
        }
        names.get("!r:hs")
    }

    /// Sliding sync's state is the room's state at the end of the timeline: an older member
    /// event of ours in the timeline does not undo the name in it (with the events in the
    /// order the SDK hands them to its handlers, it did, and stayed). Sync v2's state is the
    /// state before the timeline: there the timeline has the last word.
    #[test]
    fn the_state_at_the_end_of_the_timeline_wins_and_the_state_before_it_does_not() {
        let new = Some(Some("New".to_owned()));
        let old = member(ALICE, "$old", Some("Old"));
        // Redacted: it says nothing of a name any more.
        let mut redacted = member(ALICE, "$gone", None);
        redacted["unsigned"] = serde_json::json!({
            "redacted_because": {
                "type": "m.room.redaction",
                "event_id": "$redaction",
                "sender": "@admin:hs",
                "origin_server_ts": 2000,
                "redacts": "$gone",
                "content": { "redacts": "$gone" },
            }
        });
        let state_new = || in_state(&member(ALICE, "$new", Some("New")));

        // Sliding sync: an older event, or a redacted one, after the newer state.
        assert_eq!(
            name_after(
                SyncState::After(vec![state_new()]),
                std::slice::from_ref(&old)
            ),
            new
        );
        assert_eq!(
            name_after(SyncState::After(vec![state_new()]), &[redacted]),
            new
        );
        // A server that leaves our member event out of the state: the timeline, in order.
        assert_eq!(
            name_after(
                SyncState::After(vec![]),
                &[old.clone(), member(ALICE, "$new", Some("New"))]
            ),
            new
        );
        // Sync v2: the timeline comes after its state.
        assert_eq!(
            name_after(
                SyncState::Before(vec![in_state(&old)]),
                &[member(ALICE, "$new", Some("New"))]
            ),
            new
        );
        assert_eq!(name_after(SyncState::Before(vec![state_new()]), &[]), new);
        // Other people's events say nothing of us.
        let bob = member("@bob:hs", "$bob", Some("Bob"));
        assert_eq!(
            name_after(
                SyncState::After(vec![in_state(&bob)]),
                std::slice::from_ref(&bob)
            ),
            Some(Some("Before".to_owned()))
        );
    }

    /// One look per room and response, after our name is noted; none for a room without
    /// member events; a room left is forgotten.
    #[test]
    fn a_response_asks_one_look_per_room_whose_members_changed_with_our_name_noted() {
        let names = OwnRoomNames::default();
        names.set("!left:hs", Some("Gone soon".to_owned()));
        let message = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$said",
            "sender": "@bob:hs",
            "origin_server_ts": 1000,
            "content": { "msgtype": "m.text", "body": "hi" },
        });
        let mut leave = member(ALICE, "$leave", None);
        leave["content"] = serde_json::json!({ "membership": "leave" });
        let mut rooms = RoomUpdates::default();
        let joined = |state, timeline: &[serde_json::Value]| matrix_sdk::sync::JoinedRoomUpdate {
            state,
            timeline: matrix_sdk::sync::Timeline {
                events: timeline.iter().map(in_timeline).collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        rooms.joined.insert(
            "!named:hs".try_into().unwrap(),
            joined(
                SyncState::After(vec![in_state(&member(ALICE, "$new", Some("New")))]),
                &[
                    member(ALICE, "$old", Some("Old")),
                    member("@bob:hs", "$bob", Some("Bob")),
                    member(ALICE, "$older", Some("Older")),
                ],
            ),
        );
        rooms.joined.insert(
            "!quiet:hs".try_into().unwrap(),
            joined(SyncState::After(vec![]), &[message]),
        );
        rooms.left.insert(
            "!left:hs".try_into().unwrap(),
            matrix_sdk::sync::LeftRoomUpdate {
                timeline: matrix_sdk::sync::Timeline {
                    events: vec![in_timeline(&leave)],
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        let alice = <&UserId>::try_from(ALICE).unwrap();
        let checks = SharedRoomChecks::default();

        let mut looks = Vec::new();
        let changed = note_members(&rooms, Some(alice), &names, &checks, |room| {
            looks.push((room.to_owned(), names.get(room)));
        });
        assert!(changed);
        assert_eq!(
            looks,
            [
                ("!named:hs".to_owned(), Some(Some("New".to_owned()))),
                ("!left:hs".to_owned(), None),
            ]
        );

        // The same response again: still a look for each, but no news of us.
        let mut looks = 0;
        assert!(!note_members(&rooms, Some(alice), &names, &checks, |_| {
            looks += 1
        }));
        assert_eq!(looks, 2);
    }

    #[test]
    fn classify_fallback_picks_sync_or_state_or_none() {
        assert_eq!(
            classify_fallback(false, 0, 0, 0),
            Some(FallbackMode::SingleStateEvent)
        );
        assert_eq!(
            classify_fallback(false, 0, 0, 5),
            Some(FallbackMode::SingleStateEvent)
        );
        assert_eq!(
            classify_fallback(false, 0, 10, 0),
            Some(FallbackMode::SyncMembers)
        );
        assert_eq!(
            classify_fallback(false, 0, SHARED_ROOM_MAX_MEMBERS, 0),
            Some(FallbackMode::SyncMembers)
        );
        assert_eq!(
            classify_fallback(false, 0, SHARED_ROOM_MAX_MEMBERS + 1, 0),
            Some(FallbackMode::SingleStateEvent)
        );
        assert_eq!(
            classify_fallback(false, 0, u64::MAX, 1),
            Some(FallbackMode::SingleStateEvent)
        );
        assert_eq!(classify_fallback(true, 2, 2, 0), None);
        assert_eq!(
            classify_fallback(true, 1, 2, 0),
            Some(FallbackMode::SingleStateEvent)
        );
    }

    #[test]
    fn select_fallback_candidates_orders_dms_and_small_rooms_skips_cooldown_and_caps() {
        let now = Instant::now();
        let cooldown = MemberSyncCooldown::default();
        cooldown.record_failure("!cool:hs".to_owned(), now - Duration::from_secs(60));
        cooldown.record_failure(
            "!expired:hs".to_owned(),
            now - SHARED_ROOM_COOLDOWN - Duration::from_secs(1),
        );

        let mut raw = vec![
            FallbackCandidate {
                room_id: "!cool:hs".to_owned(),
                direct: true,
                members_count: 2,
                mode: FallbackMode::SyncMembers,
            },
            FallbackCandidate {
                room_id: "!expired:hs".to_owned(),
                direct: false,
                members_count: 3,
                mode: FallbackMode::SyncMembers,
            },
            FallbackCandidate {
                room_id: "!large-group:hs".to_owned(),
                direct: false,
                members_count: 400,
                mode: FallbackMode::SingleStateEvent,
            },
            FallbackCandidate {
                room_id: "!dm-b:hs".to_owned(),
                direct: true,
                members_count: 2,
                mode: FallbackMode::SyncMembers,
            },
            FallbackCandidate {
                room_id: "!dm-a:hs".to_owned(),
                direct: true,
                members_count: 2,
                mode: FallbackMode::SyncMembers,
            },
        ];
        for i in 0..20 {
            raw.push(FallbackCandidate {
                room_id: format!("!group-{i:02}:hs"),
                direct: false,
                members_count: 10 + i as u64,
                mode: FallbackMode::SyncMembers,
            });
        }

        let (picked, left_unqueried) =
            select_fallback_candidates(raw, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
        assert!(left_unqueried);
        assert_eq!(picked.len(), SHARED_ROOM_MAX_SYNCS);
        assert!(!picked.iter().any(|c| c.room_id == "!cool:hs"));
        assert!(!picked.iter().any(|c| c.room_id == "!large-group:hs"));
        assert_eq!(picked[0].room_id, "!dm-a:hs");
        assert_eq!(picked[1].room_id, "!dm-b:hs");
        assert_eq!(picked[2].room_id, "!expired:hs");

        // Fewer than cap and none in cooldown -> nothing left unqueried.
        let small: Vec<FallbackCandidate> = (0..3)
            .map(|i| FallbackCandidate {
                room_id: format!("!ok-{i}:hs"),
                direct: false,
                members_count: 5,
                mode: FallbackMode::SyncMembers,
            })
            .collect();
        let (picked_small, incomplete_small) =
            select_fallback_candidates(small, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
        assert_eq!(picked_small.len(), 3);
        assert!(!incomplete_small);

        // Fewer than cap, but one is in cooldown -> left_unqueried is true.
        let cooled = vec![
            FallbackCandidate {
                room_id: "!cool:hs".to_owned(),
                direct: false,
                members_count: 5,
                mode: FallbackMode::SyncMembers,
            },
            FallbackCandidate {
                room_id: "!ok:hs".to_owned(),
                direct: false,
                members_count: 5,
                mode: FallbackMode::SyncMembers,
            },
        ];
        let (picked_cooled, incomplete_cooled) =
            select_fallback_candidates(cooled, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
        assert_eq!(picked_cooled.len(), 1);
        assert!(incomplete_cooled);

        // Unknown-count (0) rooms sort after known counts within their DM / non-DM tier.
        let unknown_order = vec![
            FallbackCandidate {
                room_id: "!unknown-group:hs".to_owned(),
                direct: false,
                members_count: 0,
                mode: FallbackMode::SingleStateEvent,
            },
            FallbackCandidate {
                room_id: "!large-group:hs".to_owned(),
                direct: false,
                members_count: 400,
                mode: FallbackMode::SingleStateEvent,
            },
            FallbackCandidate {
                room_id: "!small-group:hs".to_owned(),
                direct: false,
                members_count: 5,
                mode: FallbackMode::SyncMembers,
            },
            FallbackCandidate {
                room_id: "!unknown-dm:hs".to_owned(),
                direct: true,
                members_count: 0,
                mode: FallbackMode::SingleStateEvent,
            },
            FallbackCandidate {
                room_id: "!known-dm:hs".to_owned(),
                direct: true,
                members_count: 2,
                mode: FallbackMode::SyncMembers,
            },
        ];
        let (ordered, _) =
            select_fallback_candidates(unknown_order, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
        let ordered_ids: Vec<&str> = ordered.iter().map(|c| c.room_id.as_str()).collect();
        assert_eq!(
            ordered_ids,
            [
                "!known-dm:hs",
                "!unknown-dm:hs",
                "!small-group:hs",
                "!large-group:hs",
                "!unknown-group:hs",
            ]
        );
    }

    #[test]
    fn member_sync_cooldown_prunes_and_caps_entries() {
        let base = Instant::now();
        let cooldown = MemberSyncCooldown::default();
        cooldown.record_failure("!old:hs".to_owned(), base);
        assert!(cooldown.is_cooling_down("!old:hs", base + Duration::from_secs(10)));
        assert!(!cooldown.is_cooling_down("!old:hs", base + SHARED_ROOM_COOLDOWN));

        let later = base + SHARED_ROOM_COOLDOWN + Duration::from_secs(1);
        for i in 0..(SHARED_ROOM_COOLDOWN_CAP + 10) {
            cooldown.record_failure(format!("!r{i}:hs"), later + Duration::from_millis(i as u64));
        }
        let guard = cooldown.failed.lock().unwrap();
        assert!(!guard.contains_key("!old:hs"));
        assert_eq!(guard.len(), SHARED_ROOM_COOLDOWN_CAP);
    }

    #[test]
    fn shared_room_checks_remembers_expires_caps_and_invalidates() {
        let base = Instant::now();
        let checks = SharedRoomChecks::default();
        let bob_member = MembershipCheck::Member {
            display_name: Some("Bob".to_owned()),
            avatar: None,
        };
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            bob_member.clone(),
            base,
            base,
        );
        checks.record(
            "!r1:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            base,
            base,
        );
        checks.record(
            "!r2:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            base,
            base,
        );

        assert_eq!(
            checks.get("!r1:hs", "@bob:hs", base + Duration::from_secs(60)),
            Some(bob_member.clone())
        );
        assert_eq!(
            checks.get("!r1:hs", "@carol:hs", base + Duration::from_secs(60)),
            Some(MembershipCheck::NotMember)
        );
        assert_eq!(
            checks.get("!r2:hs", "@bob:hs", base + Duration::from_secs(60)),
            Some(MembershipCheck::NotMember)
        );
        assert_eq!(checks.get("!r2:hs", "@carol:hs", base), None);

        // Expires once SHARED_ROOM_CHECK_TTL has elapsed.
        assert_eq!(
            checks.get(
                "!r1:hs",
                "@bob:hs",
                base + SHARED_ROOM_CHECK_TTL - Duration::from_secs(1)
            ),
            Some(bob_member)
        );
        assert_eq!(
            checks.get("!r1:hs", "@bob:hs", base + SHARED_ROOM_CHECK_TTL),
            None
        );

        // Targeted invalidation removes only the given (room, user).
        checks.remove_at("!r1:hs", "@bob:hs", base);
        assert_eq!(checks.get("!r1:hs", "@bob:hs", base), None);
        assert_eq!(
            checks.get("!r1:hs", "@carol:hs", base),
            Some(MembershipCheck::NotMember)
        );
        assert_eq!(
            checks.get("!r2:hs", "@bob:hs", base),
            Some(MembershipCheck::NotMember)
        );

        checks.remove_room_at("!r1:hs", base);
        assert_eq!(checks.get("!r1:hs", "@carol:hs", base), None);
        assert_eq!(
            checks.get("!r2:hs", "@bob:hs", base),
            Some(MembershipCheck::NotMember)
        );

        checks.clear_at(base);
        assert_eq!(checks.get("!r2:hs", "@bob:hs", base), None);

        // Cap enforcement: expired entries are pruned first, then oldest entry is evicted.
        let cap_checks = SharedRoomChecks::default();
        cap_checks.record(
            "!expired:hs".to_owned(),
            "@old:hs".to_owned(),
            MembershipCheck::NotMember,
            base,
            base,
        );
        let later = base + SHARED_ROOM_CHECK_TTL + Duration::from_secs(1);
        for i in 0..(SHARED_ROOM_CHECK_CAP + 5) {
            let t = later + Duration::from_millis(i as u64);
            cap_checks.record(
                format!("!r{i}:hs"),
                "@u:hs".to_owned(),
                MembershipCheck::NotMember,
                t,
                t,
            );
        }
        let newest = later + Duration::from_millis((SHARED_ROOM_CHECK_CAP + 4) as u64);
        assert_eq!(cap_checks.get("!expired:hs", "@old:hs", newest), None);
        assert_eq!(cap_checks.get("!r0:hs", "@u:hs", newest), None);
        assert_eq!(cap_checks.get("!r4:hs", "@u:hs", newest), None);
        assert_eq!(
            cap_checks.get("!r5:hs", "@u:hs", newest),
            Some(MembershipCheck::NotMember)
        );
        let state = cap_checks.0.lock().unwrap();
        assert!(!state.entries.contains_key("!expired:hs"));
        let total: usize = state.entries.values().map(HashMap::len).sum();
        assert_eq!(total, SHARED_ROOM_CHECK_CAP);
    }

    #[test]
    fn shared_room_checks_refuses_answers_asked_before_invalidation_and_bounds_marks() {
        let base = Instant::now();
        let t1 = base + Duration::from_secs(1);
        let t2 = base + Duration::from_secs(2);
        let t3 = base + Duration::from_secs(3);

        // 1. Targeted remove_at: refuses (room, user) asked at or before invalidation;
        //    other user in same room, other room, and asks strictly after invalidation stand.
        let checks = SharedRoomChecks::default();
        checks.remove_at("!r1:hs", "@bob:hs", t2);
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t1,
            t3,
        );
        assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t2,
            t3,
        );
        assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
        checks.record(
            "!r1:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            t1,
            t3,
        );
        assert_eq!(
            checks.get("!r1:hs", "@carol:hs", t3),
            Some(MembershipCheck::NotMember)
        );
        checks.record(
            "!r2:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t1,
            t3,
        );
        assert_eq!(
            checks.get("!r2:hs", "@bob:hs", t3),
            Some(MembershipCheck::NotMember)
        );
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::Member {
                display_name: Some("Bob".to_owned()),
                avatar: None,
            },
            t3,
            t3,
        );
        assert_eq!(
            checks.get("!r1:hs", "@bob:hs", t3),
            Some(MembershipCheck::Member {
                display_name: Some("Bob".to_owned()),
                avatar: None,
            })
        );

        // 2. remove_room_at: refuses every user in that room asked at or before invalidation;
        //    other rooms and queries strictly after invalidation stand.
        let checks = SharedRoomChecks::default();
        checks.remove_room_at("!r1:hs", t2);
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t1,
            t3,
        );
        checks.record(
            "!r1:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            t2,
            t3,
        );
        assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
        assert_eq!(checks.get("!r1:hs", "@carol:hs", t3), None);
        checks.record(
            "!r2:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t1,
            t3,
        );
        assert_eq!(
            checks.get("!r2:hs", "@bob:hs", t3),
            Some(MembershipCheck::NotMember)
        );
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t3,
            t3,
        );
        assert_eq!(
            checks.get("!r1:hs", "@bob:hs", t3),
            Some(MembershipCheck::NotMember)
        );

        // 3. clear_at counts for every room and user; queries strictly after clear_at stand.
        let checks = SharedRoomChecks::default();
        checks.clear_at(t2);
        checks.record(
            "!any1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t1,
            t3,
        );
        checks.record(
            "!any2:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            t2,
            t3,
        );
        assert_eq!(checks.get("!any1:hs", "@bob:hs", t3), None);
        assert_eq!(checks.get("!any2:hs", "@carol:hs", t3), None);
        checks.record(
            "!any1:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            t3,
            t3,
        );
        assert_eq!(
            checks.get("!any1:hs", "@bob:hs", t3),
            Some(MembershipCheck::NotMember)
        );

        // 4. Answers already older than SHARED_ROOM_INVALIDATION_TTL are refused even without
        //    a live invalidation mark (guards against pruned marks).
        let checks = SharedRoomChecks::default();
        let too_late = base + SHARED_ROOM_INVALIDATION_TTL;
        checks.record(
            "!slow:hs".to_owned(),
            "@bob:hs".to_owned(),
            MembershipCheck::NotMember,
            base,
            too_late,
        );
        assert_eq!(checks.get("!slow:hs", "@bob:hs", too_late), None);

        // 5. Invalidation marks prune after SHARED_ROOM_INVALIDATION_TTL and stay bounded by
        //    SHARED_ROOM_INVALIDATION_CAP; evicted oldest marks raise cleared_at fail-closed.
        let checks = SharedRoomChecks::default();
        checks.remove_at("!expired:hs", "@old:hs", base);
        let later = base + SHARED_ROOM_INVALIDATION_TTL + Duration::from_secs(1);
        for i in 0..(SHARED_ROOM_INVALIDATION_CAP + 5) {
            let t = later + Duration::from_millis(i as u64);
            if i % 2 == 0 {
                checks.remove_room_at(&format!("!r{i}:hs"), t);
            } else {
                checks.remove_at(&format!("!r{i}:hs"), "@u:hs", t);
            }
        }
        let newest = later + Duration::from_millis((SHARED_ROOM_INVALIDATION_CAP + 4) as u64);
        {
            let state = checks.0.lock().unwrap();
            assert!(!state.user_invalidated.contains_key("!expired:hs"));
            assert_eq!(state.invalidation_count(), SHARED_ROOM_INVALIDATION_CAP);
            assert_eq!(state.cleared_at, Some(later + Duration::from_millis(4)));
        }
        // Evicted mark at later+4ms still blocks older asks fail-closed...
        checks.record(
            "!r4:hs".to_owned(),
            "@u:hs".to_owned(),
            MembershipCheck::NotMember,
            later + Duration::from_millis(4),
            newest,
        );
        assert_eq!(checks.get("!r4:hs", "@u:hs", newest), None);
        // ...while an un-invalidated room asked after later+4ms still stands.
        let after_evicted = later + Duration::from_millis(5);
        checks.record(
            "!fresh:hs".to_owned(),
            "@u:hs".to_owned(),
            MembershipCheck::NotMember,
            after_evicted,
            newest,
        );
        assert_eq!(
            checks.get("!fresh:hs", "@u:hs", newest),
            Some(MembershipCheck::NotMember)
        );
    }

    #[test]
    fn note_members_invalidates_shared_room_checks_on_member_event_limited_sync_and_leave() {
        let now = Instant::now();
        let names = OwnRoomNames::default();
        let checks = SharedRoomChecks::default();
        let member_status = || MembershipCheck::Member {
            display_name: None,
            avatar: None,
        };
        checks.record(
            "!r1:hs".to_owned(),
            "@bob:hs".to_owned(),
            member_status(),
            now,
            now,
        );
        checks.record(
            "!r1:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            now,
            now,
        );
        checks.record(
            "!r2:hs".to_owned(),
            "@bob:hs".to_owned(),
            member_status(),
            now,
            now,
        );
        checks.record(
            "!r2:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            now,
            now,
        );
        checks.record(
            "!left:hs".to_owned(),
            "@bob:hs".to_owned(),
            member_status(),
            now,
            now,
        );
        checks.record(
            "!left:hs".to_owned(),
            "@carol:hs".to_owned(),
            MembershipCheck::NotMember,
            now,
            now,
        );

        let message = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$msg",
            "sender": "@carol:hs",
            "origin_server_ts": 1000,
            "content": { "msgtype": "m.text", "body": "hello" },
        });
        let mut rooms = RoomUpdates::default();
        rooms.joined.insert(
            "!r1:hs".try_into().unwrap(),
            matrix_sdk::sync::JoinedRoomUpdate {
                state: SyncState::After(vec![]),
                timeline: matrix_sdk::sync::Timeline {
                    events: vec![
                        in_timeline(&member("@bob:hs", "$m1", Some("Bob"))),
                        in_timeline(&message),
                    ],
                    limited: false,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        rooms.joined.insert(
            "!r2:hs".try_into().unwrap(),
            matrix_sdk::sync::JoinedRoomUpdate {
                state: SyncState::After(vec![]),
                timeline: matrix_sdk::sync::Timeline {
                    events: vec![in_timeline(&message)],
                    limited: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        rooms
            .left
            .insert("!left:hs".try_into().unwrap(), Default::default());

        let alice = <&UserId>::try_from(ALICE).unwrap();
        note_members(&rooms, Some(alice), &names, &checks, |_| {});

        assert_eq!(checks.get("!r1:hs", "@bob:hs", now), None);
        assert_eq!(
            checks.get("!r1:hs", "@carol:hs", now),
            Some(MembershipCheck::NotMember)
        );
        assert_eq!(checks.get("!r2:hs", "@bob:hs", now), None);
        assert_eq!(checks.get("!r2:hs", "@carol:hs", now), None);
        assert_eq!(checks.get("!left:hs", "@bob:hs", now), None);
        assert_eq!(checks.get("!left:hs", "@carol:hs", now), None);

        // Unrelated message alone preserves cached entries.
        let mut quiet = RoomUpdates::default();
        quiet.joined.insert(
            "!r1:hs".try_into().unwrap(),
            matrix_sdk::sync::JoinedRoomUpdate {
                state: SyncState::After(vec![]),
                timeline: matrix_sdk::sync::Timeline {
                    events: vec![in_timeline(&message)],
                    limited: false,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        note_members(&quiet, Some(alice), &names, &checks, |_| {});
        assert_eq!(
            checks.get("!r1:hs", "@carol:hs", now),
            Some(MembershipCheck::NotMember)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn collect_shared_rooms_advances_across_popups_and_uses_single_state_for_unknown_counts()
    {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::matrix::spaces::fake;

        let bob_joined_r00 = Arc::new(AtomicBool::new(false));
        let mut joined_rooms = serde_json::Map::new();
        for i in 0..15 {
            joined_rooms.insert(format!("!r{i:02}:localhost"), fake::joined(false, vec![]));
        }
        let flag = bob_joined_r00.clone();
        let server = fake::Server::answering(
            serde_json::json!({ "join": joined_rooms }),
            Box::new(move |req| {
                if req.method != "GET" || !req.path.contains("/state/m.room.member/") {
                    return None;
                }
                if req.path
                    == "/_matrix/client/v3/rooms/!r14:localhost/state/m.room.member/@bob:localhost"
                {
                    Some(fake::Reply::Json(
                        r#"{"membership":"join","displayname":"Bob From State"}"#.to_owned(),
                    ))
                } else if req.path
                    == "/_matrix/client/v3/rooms/!r00:localhost/state/m.room.member/@bob:localhost"
                    && flag.load(Ordering::SeqCst)
                {
                    Some(fake::Reply::Json(
                        r#"{"membership":"join","displayname":"Bob Joined R00"}"#.to_owned(),
                    ))
                } else {
                    Some(fake::Reply::Status(
                        404,
                        r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                    ))
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let names = OwnRoomNames::default();
        let bob = <&UserId>::try_from("@bob:localhost").unwrap();
        let alice = <&UserId>::try_from(fake::ME).unwrap();

        let state_requests = || {
            server
                .requests()
                .into_iter()
                .filter(|r| r.method == "GET" && r.path.contains("/state/m.room.member/"))
                .count()
        };
        let members_requests = || {
            server
                .requests()
                .into_iter()
                .filter(|r| r.method == "GET" && r.path.ends_with("/members"))
                .count()
        };

        // Popup 1: first 12 rooms queried via single-state event, zero /members requests.
        let p1 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
        assert!(p1.rooms.is_empty());
        assert!(p1.incomplete);
        assert_eq!(state_requests(), SHARED_ROOM_MAX_SYNCS);
        assert_eq!(members_requests(), 0);

        // Popup 2: advances past cached rooms to query the remaining 3, finding !r14:localhost.
        let p2 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
        assert_eq!(
            p2.rooms
                .iter()
                .map(|r| r.room_id.as_str())
                .collect::<Vec<_>>(),
            ["!r14:localhost"]
        );
        assert!(!p2.incomplete);
        assert_eq!(p2.member_name.as_deref(), Some("Bob From State"));
        assert_eq!(state_requests(), 15);
        assert_eq!(members_requests(), 0);

        // Popup 3: all 15 rooms hit SharedRoomChecks with zero additional HTTP requests.
        let p3 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
        assert_eq!(
            p3.rooms
                .iter()
                .map(|r| r.room_id.as_str())
                .collect::<Vec<_>>(),
            ["!r14:localhost"]
        );
        assert!(!p3.incomplete);
        assert_eq!(state_requests(), 15);
        assert_eq!(members_requests(), 0);

        // Bob joins !r00:localhost -> sync member event invalidates only (!r00:localhost, @bob:localhost).
        bob_joined_r00.store(true, Ordering::SeqCst);
        let mut updates = RoomUpdates::default();
        updates.joined.insert(
            "!r00:localhost".try_into().unwrap(),
            matrix_sdk::sync::JoinedRoomUpdate {
                state: SyncState::After(vec![]),
                timeline: matrix_sdk::sync::Timeline {
                    events: vec![in_timeline(&member(
                        bob.as_str(),
                        "$join-r00",
                        Some("Bob Joined R00"),
                    ))],
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        note_members(&updates, Some(alice), &names, &checks, |_| {});

        // Popup 4: re-queries only !r00:localhost (1 request) and returns both shared rooms.
        let p4 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
        let mut ids: Vec<&str> = p4.rooms.iter().map(|r| r.room_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["!r00:localhost", "!r14:localhost"]);
        assert!(!p4.incomplete);
        assert_eq!(state_requests(), 16);
        assert_eq!(members_requests(), 0);
    }

    /// The store can have somebody in a room that they have left. The server is asked, of as many
    /// rooms at a time as for those that the store does not have them in, which go first; the
    /// next look asks for the next ones. Where it does not say, the store's word stands.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_shared_room_that_they_have_left_is_not_named() {
        const BOB: &str = "@bob:localhost";
        let bob = |membership: &str| serde_json::json!({ "membership": membership });
        let stored = || fake::state("m.room.member", BOB, bob("join"));
        let mut rooms = serde_json::Map::new();
        for i in 0..10 {
            rooms.insert(format!("!new{i}:localhost"), fake::joined(false, vec![]));
        }
        for name in ["left0", "left1", "silent", "still", "left2", "opened"] {
            let room = fake::joined(false, vec![stored()]);
            rooms.insert(format!("!{name}:localhost"), room);
        }
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, asked) = request.path.split_once("/state/m.room.member/")?;
                assert_eq!(asked, BOB);
                Some(match room.rsplit('/').next()? {
                    "!still:localhost" => Reply::Json(bob("join").to_string()),
                    "!left1:localhost" | "!left2:localhost" => {
                        Reply::Json(bob("leave").to_string())
                    }
                    "!silent:localhost" => {
                        let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                        Reply::Status(400, body.to_owned())
                    }
                    _ => {
                        let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                        Reply::Status(404, body.to_owned())
                    }
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let target = <&UserId>::try_from(BOB).unwrap();
        // The room that the details were opened from is looked up by itself.
        let opened = Some("!opened:localhost");
        for (look, asked, named) in [
            (1, 12, &["left2", "opened", "silent", "still"][..]),
            (2, 15, &["opened", "silent", "still"]),
            // (Whatever is wrong there, other people's looks do not suffer from it.)
            (3, 16, &["opened", "silent", "still"]),
        ] {
            let found =
                collect_shared_rooms(&client, &left, target, opened, &cooldown, &checks).await;
            let mut rooms: Vec<&str> = (found.rooms.iter())
                .map(|room| {
                    room.room_id
                        .trim_matches('!')
                        .trim_end_matches(":localhost")
                })
                .collect();
            rooms.sort_unstable();
            assert_eq!(rooms, named, "look {look}");
            assert!(!found.incomplete, "look {look}");
            let requests = server.requests();
            let of_state = requests.iter().filter(|it| it.path.contains("/state/"));
            assert_eq!(of_state.count(), asked, "look {look}");
            for room in found.rooms {
                assert!(!cooldown.is_cooling_down(&room.room_id, Instant::now()));
            }
        }
    }

    /// Nobody asks the server in which rooms we are ourselves.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_rooms_shared_with_oneself_are_known() {
        let ours = fake::state(
            "m.room.member",
            fake::ME,
            serde_json::json!({ "membership": "join" }),
        );
        let rooms = serde_json::json!({
            "!known:localhost": fake::joined(false, vec![ours]),
            "!not_loaded:localhost": fake::joined(false, vec![]),
            "!a_space:localhost": fake::joined(true, vec![]),
        });
        let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let me = <&UserId>::try_from(fake::ME).unwrap();
        let found = collect_shared_rooms(&client, &left, me, None, &cooldown, &checks).await;
        let mut rooms: Vec<&str> = found.rooms.iter().map(|it| it.room_id.as_str()).collect();
        rooms.sort_unstable();
        assert_eq!(rooms, ["!known:localhost", "!not_loaded:localhost"]);
        assert!(!found.incomplete);
        let requests = server.requests();
        assert!(!requests.iter().any(|it| it.path.contains("member")));
    }

    /// What somebody is called in a room that they have left is not what they are called.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_name_from_a_room_that_they_have_left_is_not_used() {
        const BOB: &str = "@bob:localhost";
        let member = |membership: &str, name: &str| {
            serde_json::json!({
                "membership": membership, "displayname": name, "avatar_url": "mxc://localhost/bob",
            })
        };
        let was_there = fake::state("m.room.member", BOB, member("join", "Old Bob"));
        let is_there = fake::state("m.room.member", BOB, member("join", "Bob"));
        let rooms = serde_json::json!({
            "!a_left:localhost": fake::joined(false, vec![was_there]),
            "!still:localhost": fake::joined(false, vec![is_there]),
        });
        for (still, name) in [("join", Some("New Bob")), ("leave", None)] {
            let server = fake::Server::answering(
                serde_json::json!({ "join": rooms }),
                Box::new(move |request| {
                    let (room, _) = request.path.split_once("/state/m.room.member/")?;
                    let now = match room.rsplit('/').next()? {
                        "!still:localhost" => still,
                        _ => "leave",
                    };
                    Some(Reply::Json(member(now, "New Bob").to_string()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let left = LeftRooms::default();
            let cooldown = MemberSyncCooldown::default();
            let checks = SharedRoomChecks::default();
            let target = <&UserId>::try_from(BOB).unwrap();
            let found =
                collect_shared_rooms(&client, &left, target, None, &cooldown, &checks).await;
            assert_eq!(found.member_name.as_deref(), name, "{still}");
            // Nor is it where nothing else has a name: not as the server is asked, and not
            // while its answer is remembered.
            let names = OwnRoomNames::default();
            for checks in [SharedRoomChecks::default(), checks] {
                let look =
                    fetch_user_profile(&client, &left, BOB, None, &names, &cooldown, &checks);
                let profile = look.await.unwrap();
                assert_eq!(profile.display_name.as_deref(), name, "{still}");
                assert_eq!(profile.avatar.is_some(), name.is_some(), "{still}");
            }
        }
    }

    /// The same once the store knows that they have left. But in the room that they are looked up
    /// in, their messages have the name and the picture that they had there.
    #[tokio::test(flavor = "multi_thread")]
    async fn somebody_who_left_has_the_name_from_there_only_where_they_are_looked_up_there() {
        const BOB: &str = "@bob:localhost";
        const PICTURE: &str = "mxc://localhost/bob";
        for membership in ["leave", "ban"] {
            let gone = serde_json::json!({
                "membership": membership, "displayname": "Old Bob", "avatar_url": PICTURE,
            });
            let left_it = fake::state("m.room.member", BOB, gone);
            let rooms = serde_json::json!({
                "!a_left:localhost": fake::joined(false, vec![left_it]),
            });
            let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
            let client = fake::client(&server).await;
            let left = LeftRooms::default();
            let names = OwnRoomNames::default();
            let cooldown = MemberSyncCooldown::default();
            for (room, known) in [(None, false), (Some("!a_left:localhost"), true)] {
                let checks = SharedRoomChecks::default();
                let look =
                    fetch_user_profile(&client, &left, BOB, room, &names, &cooldown, &checks);
                let profile = look.await.unwrap();
                let name = known.then_some("Old Bob");
                assert_eq!(profile.display_name.as_deref(), name, "{membership}");
                let picture = known.then_some(PICTURE);
                assert_eq!(profile.avatar.as_deref(), picture, "{membership}");
            }
        }
    }

    /// Whoever the store has in a room is shown there soon, however long the server takes to say
    /// so, too. Being slow is no fault: the next look asks it again. Rooms that nobody knows
    /// about are waited for longer, and come first.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_server_does_not_hold_up_what_the_store_knows_of_shared_rooms() {
        const BOB: &str = "@bob:localhost";
        let member = |membership: &str| serde_json::json!({ "membership": membership });
        let stored = || fake::state("m.room.member", BOB, member("join"));
        let all: Vec<String> = (0..6).map(|n| format!("!stored{n}:localhost")).collect();
        for unknown in [0, 4] {
            let mut rooms = serde_json::Map::new();
            for room in &all {
                rooms.insert(room.clone(), fake::joined(false, vec![stored()]));
            }
            for n in 0..unknown {
                rooms.insert(format!("!new{n}:localhost"), fake::joined(false, vec![]));
            }
            let of_stored = Arc::new(tokio::sync::Semaphore::new(0));
            let held = of_stored.clone();
            let server = fake::Server::answering(
                serde_json::json!({ "join": rooms }),
                Box::new(move |request| {
                    let (room, _) = request.path.split_once("/state/m.room.member/")?;
                    Some(match room.rsplit('/').next()? {
                        // They have left this one, and are in the others.
                        "!stored0:localhost" => {
                            Reply::Held(held.clone(), member("leave").to_string())
                        }
                        room if room.starts_with("!stored") => {
                            Reply::Held(held.clone(), member("join").to_string())
                        }
                        _ => Reply::Json(member("join").to_string()),
                    })
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let left = LeftRooms::default();
            let cooldown = MemberSyncCooldown::default();
            let checks = SharedRoomChecks::default();
            let target = <&UserId>::try_from(BOB).unwrap();
            let asked = |room: &str| {
                let requests = server.requests();
                let of_room = |path: &str| path.contains("/state/") && path.contains(room);
                requests.iter().filter(|it| of_room(&it.path)).count()
            };
            let look = || async {
                let began = Instant::now();
                let found =
                    collect_shared_rooms(&client, &left, target, None, &cooldown, &checks).await;
                let mut rooms: Vec<String> =
                    found.rooms.into_iter().map(|room| room.room_id).collect();
                rooms.sort_unstable();
                assert!(!found.incomplete, "{unknown}");
                rooms.retain(|room| room.starts_with("!stored"));
                (rooms, began.elapsed())
            };

            let (rooms, took) = look().await;
            assert_eq!(rooms, all, "{unknown}");
            assert!(took < SHARED_ROOM_SYNC_TIMEOUT / 2, "{unknown}: {took:?}");
            assert_eq!(asked("!new"), unknown);
            // As many as are asked at a time; the others were not asked too late, for nobody.
            assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY, "{unknown}");

            // The server is quick again: the same rooms are asked about once more.
            of_stored.add_permits(100);
            let (rooms, _) = look().await;
            assert_eq!(rooms, all[1..], "{unknown}");
            assert_eq!(asked("!new"), unknown);
            assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY + all.len());
            // And now it is known.
            let (rooms, _) = look().await;
            assert_eq!(rooms, all[1..], "{unknown}");
            assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY + all.len());
        }
    }

    /// Rooms that nobody knows about may take all of the time that the others have. Those are not
    /// asked about too late, and it is no failure of theirs.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_shared_room_that_was_not_asked_about_in_time_is_asked_about_at_the_next_look() {
        const BOB: &str = "@bob:localhost";
        let member = |membership: &str| serde_json::json!({ "membership": membership });
        let mut rooms = serde_json::Map::new();
        for n in 0..SHARED_ROOM_CONCURRENCY {
            rooms.insert(format!("!new{n}:localhost"), fake::joined(false, vec![]));
        }
        let stored = fake::state("m.room.member", BOB, member("join"));
        let room = fake::joined(false, vec![stored]);
        rooms.insert("!stored:localhost".to_owned(), room);
        let of_new = Arc::new(tokio::sync::Semaphore::new(0));
        let held = of_new.clone();
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, _) = request.path.split_once("/state/m.room.member/")?;
                Some(match room.rsplit('/').next()? {
                    "!stored:localhost" => Reply::Json(member("leave").to_string()),
                    _ => Reply::Held(held.clone(), member("join").to_string()),
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let target = <&UserId>::try_from(BOB).unwrap();
        let answers = async {
            tokio::time::sleep(SHARED_ROOM_STORED_TIMEOUT + Duration::from_millis(300)).await;
            of_new.add_permits(100);
        };
        let look = || collect_shared_rooms(&client, &left, target, None, &cooldown, &checks);
        let (first, ()) = tokio::join!(look(), answers);
        let second = look().await;
        for (found, named) in [(first, true), (second, false)] {
            assert!(!found.incomplete, "{named}");
            let rooms: Vec<&str> = found.rooms.iter().map(|it| it.room_id.as_str()).collect();
            assert_eq!(rooms.contains(&"!stored:localhost"), named, "{rooms:?}");
            let unknown = rooms.iter().filter(|it| it.starts_with("!new")).count();
            assert_eq!(unknown, SHARED_ROOM_CONCURRENCY);
        }
        let requests = server.requests();
        let of_stored = requests.iter().filter(|it| it.path.contains("!stored"));
        assert_eq!(of_stored.count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_user_profile_uses_shared_room_member_name_when_remote_profile_is_empty() {
        use crate::matrix::spaces::fake;

        let server = fake::Server::answering(
            serde_json::json!({ "join": {
                "!shared:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(|req| {
                if req.method == "GET" && req.path == "/_matrix/client/v3/profile/@bob:localhost" {
                    Some(fake::Reply::Json("{}".to_owned()))
                } else if req.method == "GET"
                    && req.path
                        == "/_matrix/client/v3/rooms/!shared:localhost/state/m.room.member/@bob:localhost"
                {
                    Some(fake::Reply::Json(
                        r#"{"membership":"join","displayname":"Bob Shared"}"#.to_owned(),
                    ))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let names = OwnRoomNames::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();

        let profile = fetch_user_profile(
            &client,
            &left,
            "@bob:localhost",
            None,
            &names,
            &cooldown,
            &checks,
        )
        .await
        .unwrap();
        assert_eq!(profile.display_name.as_deref(), Some("Bob Shared"));
        assert!(
            profile
                .shared_rooms
                .iter()
                .any(|r| r.room_id == "!shared:localhost")
        );
        let state_requests = || {
            server
                .requests()
                .into_iter()
                .filter(|r| r.method == "GET" && r.path.contains("/state/m.room.member/"))
                .count()
        };
        assert_eq!(state_requests(), 1);

        // Popup 2 hits SharedRoomChecks and still preserves the remembered display name.
        let profile2 = fetch_user_profile(
            &client,
            &left,
            "@bob:localhost",
            None,
            &names,
            &cooldown,
            &checks,
        )
        .await
        .unwrap();
        assert_eq!(profile2.display_name.as_deref(), Some("Bob Shared"));
        assert!(
            profile2
                .shared_rooms
                .iter()
                .any(|r| r.room_id == "!shared:localhost")
        );
        assert_eq!(state_requests(), 1);
    }

    #[tokio::test]
    async fn fetch_user_profile_excludes_joined_spaces_from_shared_rooms() {
        use crate::matrix::spaces::fake;

        let bob_member = serde_json::json!({
            "type": "m.room.member",
            "state_key": "@bob:localhost",
            "sender": "@bob:localhost",
            "event_id": "$bob_in_space",
            "origin_server_ts": 1,
            "content": { "membership": "join", "displayname": "Bob In Space" }
        });
        let server = fake::Server::answering(
            serde_json::json!({ "join": {
                "!space:localhost": fake::joined(true, vec![bob_member]),
                "!room:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(|req| {
                if req.method == "GET" && req.path == "/_matrix/client/v3/profile/@bob:localhost" {
                    Some(fake::Reply::Json("{}".to_owned()))
                } else if req.method == "GET"
                    && req.path
                        == "/_matrix/client/v3/rooms/!room:localhost/state/m.room.member/@bob:localhost"
                {
                    Some(fake::Reply::Json(r#"{"membership":"join"}"#.to_owned()))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let names = OwnRoomNames::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();

        // M8 Pass 1: cached member in joined space contributes fallback display name,
        // while the space itself MUST NOT appear in shared_rooms.
        let profile = fetch_user_profile(
            &client,
            &left,
            "@bob:localhost",
            None,
            &names,
            &cooldown,
            &checks,
        )
        .await
        .unwrap();
        assert_eq!(profile.display_name.as_deref(), Some("Bob In Space"));
        assert!(
            profile
                .shared_rooms
                .iter()
                .all(|r| r.room_id != "!space:localhost"),
            "joined space leaked into shared_rooms: {:?}",
            profile.shared_rooms
        );
        assert!(
            profile
                .shared_rooms
                .iter()
                .any(|r| r.room_id == "!room:localhost")
        );

        // M8 context_room_info: opening a member from Space Info (`room_id = Some("!space:localhost")`)
        // MUST also exclude the space from shared_rooms.
        let from_space = fetch_user_profile(
            &client,
            &left,
            "@bob:localhost",
            Some("!space:localhost"),
            &names,
            &cooldown,
            &checks,
        )
        .await
        .unwrap();
        assert!(
            from_space
                .shared_rooms
                .iter()
                .all(|r| r.room_id != "!space:localhost"),
            "context space leaked into shared_rooms: {:?}",
            from_space.shared_rooms
        );
    }

    /// What the details say of `user` in `room`.
    pub(in crate::matrix) async fn profile_in(
        client: &Client,
        user: &str,
        room: &str,
    ) -> UserProfile {
        fetch_user_profile(
            client,
            &LeftRooms::default(),
            user,
            Some(room),
            &OwnRoomNames::default(),
            &MemberSyncCooldown::default(),
            &SharedRoomChecks::default(),
        )
        .await
        .unwrap()
    }

    /// The details of a person tell three things apart: what they are in the room, that they
    /// are not in it, and that nobody could say.
    #[tokio::test]
    async fn the_details_tell_who_is_not_in_the_room_from_what_is_not_known() {
        use crate::matrix::spaces::fake;

        const PATH: &str = "/state/m.room.member/@bob:localhost";
        let bob = |membership: &str| {
            let content = serde_json::json!({ "membership": membership });
            fake::state("m.room.member", "@bob:localhost", content)
        };
        let server = fake::Server::answering(
            serde_json::json!({
                "join": {
                    "!joined:localhost": fake::joined(false, vec![bob("join")]),
                    "!banned:localhost": fake::joined(false, vec![bob("ban")]),
                    "!removed:localhost": fake::joined(false, vec![bob("leave")]),
                    "!never:localhost": fake::joined(false, vec![]),
                    "!silent:localhost": fake::joined(false, vec![]),
                },
                "invite": { "!invited:localhost": fake::invited(false) },
                "leave": { "!left:localhost": fake::left(false) },
            }),
            Box::new(|request| match request.path.as_str() {
                "/_matrix/client/v3/profile/@bob:localhost" => {
                    Some(fake::Reply::Json(r#"{"displayname":"Bob"}"#.to_owned()))
                }
                path if path.ends_with(PATH) && path.contains("!never:") => {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    Some(fake::Reply::Status(404, body.to_owned()))
                }
                path if path.ends_with(PATH) && path.contains("!silent:") => {
                    let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                    Some(fake::Reply::Status(400, body.to_owned()))
                }
                _ => None,
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let told = async |room: &str| {
            let profile = profile_in(&client, "@bob:localhost", room).await;
            profile.room_member
        };
        for (room, banned) in [("!joined:localhost", false), ("!banned:localhost", true)] {
            let membership = told(room).await;
            let member = membership.member().expect("a member");
            assert_eq!(member.banned, banned, "{room}");
        }
        for room in [
            "!removed:localhost",
            "!never:localhost",
            "!invited:localhost",
            "!left:localhost",
        ] {
            assert!(told(room).await == Membership::Gone, "{room}");
        }
        for room in ["!silent:localhost", "!elsewhere:localhost"] {
            assert!(told(room).await == Membership::Unknown, "{room}");
        }
    }

    /// The store may have somebody as they were: the server says what they are now. Where it
    /// does not answer, the store's word stands.
    #[tokio::test]
    async fn the_details_say_what_somebody_is_in_the_room_now() {
        use crate::matrix::spaces::fake;

        const BOB: &str = "@bob:localhost";
        // The store has bob as a member with level 0 in all of them.
        const ROOMS: [&str; 5] = [
            "!promoted:localhost",
            "!admin:localhost",
            "!banned:localhost",
            "!removed:localhost",
            "!silent:localhost",
        ];
        let levels = |bob: i64| serde_json::json!({ "users": { fake::ME: 100, BOB: bob } });
        let bob = |membership: &str| serde_json::json!({ "membership": membership });
        let stored = || {
            let bob = fake::state("m.room.member", BOB, bob("join"));
            let levels = fake::state("m.room.power_levels", "", levels(0));
            fake::joined(false, vec![bob, levels])
        };
        let rooms = ROOMS.map(|room| (room.to_owned(), stored()));
        let rooms: serde_json::Map<_, _> = rooms.into_iter().collect();
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, asked) = request.path.split_once("/state/")?;
                let (membership, level) = match room.rsplit('/').next()? {
                    "!promoted:localhost" => ("join", 50),
                    "!admin:localhost" => ("join", 100),
                    "!banned:localhost" => ("ban", 0),
                    "!removed:localhost" => ("leave", 0),
                    _ => {
                        let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                        return Some(fake::Reply::Status(400, body.to_owned()));
                    }
                };
                let content = match asked.starts_with("m.room.power_levels") {
                    true => levels(level),
                    false => bob(membership),
                };
                Some(fake::Reply::Json(content.to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        // Their level and whether they are banned, how many admins there are, and whether the
        // room is one of those shared with them.
        for (room, member, admins, shared) in [
            ("!promoted:localhost", Some((50, false)), 1, true),
            ("!admin:localhost", Some((100, false)), 2, true),
            ("!banned:localhost", Some((0, true)), 1, false),
            ("!removed:localhost", None, 0, false),
            ("!silent:localhost", Some((0, false)), 1, true),
        ] {
            let profile = profile_in(&client, BOB, room).await;
            let told = profile.room_member.member();
            assert_eq!(told.map(|m| (m.power_level, m.banned)), member, "{room}");
            assert_eq!(profile.admin_count, admins, "{room}");
            let mut rooms = profile.shared_rooms.iter();
            assert_eq!(rooms.any(|one| one.room_id == room), shared, "{room}");
        }
    }

    /// Your picture and a room's are made ready by the same code: with the setting on they
    /// go without their metadata, from memory as from the disk, and one that cannot be
    /// cleaned does not go; with it off they go as they are.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_avatar_goes_without_its_metadata_or_not_at_all() {
        use image::ImageFormat;

        use crate::matrix::spaces::fake;
        use crate::picture_metadata::tests::{full, tells};

        let server = fake::Server::start(serde_json::json!({ "join": {} })).await;
        let client = fake::client(&server).await;
        let scratch = crate::upload::tests::Scratch::new("avatar-metadata");
        let in_memory = |name: &str, bytes: &[u8]| Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: bytes.into(),
            video: None,
            small: None,
        };
        for format in [
            ImageFormat::Jpeg,
            ImageFormat::Png,
            ImageFormat::WebP,
            ImageFormat::Gif,
            ImageFormat::Bmp,
        ] {
            let face = full(format, 6);
            let path = scratch.file("face", &face);
            for source in [in_memory("face", &face), Source::Path(path)] {
                let ready = |metadata| prepare_avatar_upload(&client, source.clone(), metadata);
                let (mime, bytes) = ready(Metadata::Keep).await.unwrap();
                assert_eq!(mime.essence_str(), format.to_mime_type());
                assert!(bytes == face, "{format:?}");
                let (mime, bytes) = ready(Metadata::Remove).await.unwrap();
                assert_eq!(mime.essence_str(), format.to_mime_type());
                assert!(!tells(&bytes), "{format:?}");
                let clean = picture_metadata::clean("face", None, face.clone()).unwrap();
                assert!(bytes == clean, "{format:?}");
            }
        }
        // Read as a picture by its header, and damaged behind it.
        let mut damaged = full(ImageFormat::Png, 6);
        damaged.truncate(damaged.len() / 2);
        let path = scratch.file("damaged.png", &damaged);
        for source in [in_memory("damaged.png", &damaged), Source::Path(path)] {
            let ready = |metadata| prepare_avatar_upload(&client, source.clone(), metadata);
            assert!(ready(Metadata::Keep).await.unwrap().1 == damaged);
            assert_eq!(
                ready(Metadata::Remove).await.unwrap_err(),
                "Not sent, its metadata could not be removed: damaged.png. Turn off Remove \
                 picture metadata to send it as it is"
            );
        }
        // A picture of a kind that is no avatar either way.
        for (name, _, bytes) in crate::upload::tests::uncleanable() {
            let path = scratch.file(name, &bytes);
            for source in [in_memory(name, &bytes), Source::Path(path)] {
                let refused = prepare_avatar_upload(&client, source, Metadata::Remove).await;
                assert!(refused.is_err(), "{name}");
            }
        }
    }

    /// Your avatar from bytes in memory (the browser's, web phase 2 step 8): bytes
    /// that are no picture are refused by the worker too; a picture is set, the server
    /// holds what was given, and it is removed again.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn own_avatar_from_bytes_is_set_and_removed() {
        use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
        use matrix_sdk::ruma::events::room::MediaSource;

        use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
        use crate::paths::Paths;

        async fn next(
            events: &mut crate::matrix::MatrixEventRx,
            step: &str,
            mut pick: impl FnMut(MatrixEvent) -> Option<MatrixEvent>,
        ) -> MatrixEvent {
            tokio::time::timeout(Duration::from_secs(45), async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => {
                            panic!("worker error: {err}")
                        }
                        other => {
                            if let Some(found) = pick(other) {
                                return found;
                            }
                        }
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for: {step}"))
        }
        let avatar_result = |e: MatrixEvent| {
            matches!(
                e,
                MatrixEvent::OwnProfileResult {
                    what: OwnProfileAction::Avatar,
                    ..
                }
            )
            .then_some(e)
        };
        let bytes = |name: &str, data: &[u8]| Source::Bytes {
            name: name.to_owned(),
            mime: "image/png".to_owned(),
            data: data.into(),
            video: None,
            small: None,
        };

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root =
            std::env::temp_dir().join(format!("matrix-rat-avatar-bytes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.clone(),
            username: username.clone(),
            password: password.clone().into(),
        });
        let before = match next(&mut events, "initial own profile", |e| {
            matches!(e, MatrixEvent::OwnProfile(_)).then_some(e)
        })
        .await
        {
            MatrixEvent::OwnProfile(profile) => profile.avatar,
            _ => unreachable!(),
        };

        // Called a picture, typed as one by the browser, and none: refused.
        handle.send(MatrixCmd::SetOwnAvatar {
            metadata: Metadata::Keep,
            source: bytes("me.png", b"no picture at all"),
        });
        let MatrixEvent::OwnProfileResult { result, .. } =
            next(&mut events, "refused avatar", avatar_result).await
        else {
            unreachable!()
        };
        assert_eq!(result.unwrap_err(), "me.png is not a supported image");

        let mut png = Vec::new();
        crate::images::demo_picture(40, 24)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        handle.send(MatrixCmd::SetOwnAvatar {
            metadata: Metadata::Keep,
            source: bytes("Pictures/me.png", &png),
        });
        let MatrixEvent::OwnProfileResult { result, .. } =
            next(&mut events, "set avatar", avatar_result).await
        else {
            unreachable!()
        };
        result.expect("set avatar from bytes");
        let MatrixEvent::OwnProfile(profile) = next(&mut events, "avatar synced", |e| {
            matches!(&e, MatrixEvent::OwnProfile(p) if p.avatar.is_some() && p.avatar != before)
                .then_some(e)
        })
        .await
        else {
            unreachable!()
        };
        // What the server holds is what was given.
        let mxc = profile.avatar.unwrap();
        let checker = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        checker
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat avatar test")
            .send()
            .await
            .unwrap();
        let request = MediaRequestParameters {
            source: MediaSource::Plain(OwnedMxcUri::from(mxc)),
            format: MediaFormat::File,
        };
        let held = checker.media().get_media_content(&request, false).await;
        let _ = checker.logout().await;

        handle.send(MatrixCmd::RemoveOwnAvatar);
        let removed = next(&mut events, "remove avatar", |e| {
            matches!(
                e,
                MatrixEvent::OwnProfileResult {
                    what: OwnProfileAction::RemoveAvatar,
                    ..
                }
            )
            .then_some(e)
        })
        .await;
        handle.send(MatrixCmd::Logout);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = events.recv().await {
                if matches!(event, MatrixEvent::NeedLogin { .. }) {
                    break;
                }
            }
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(held.expect("the avatar could not be fetched"), png);
        let MatrixEvent::OwnProfileResult { result, .. } = removed else {
            unreachable!()
        };
        result.expect("remove avatar");
    }

    #[tokio::test]
    #[ignore = "needs a local homeserver"]
    async fn own_profile_room_name_avatar_and_user_info_sync() {
        use std::io::Cursor;
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;
        use matrix_sdk::ruma::OwnedRoomId;

        use crate::format::Outgoing;
        use crate::matrix::{
            Answer, Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, VerifyCmd, spawn,
        };
        use crate::paths::Paths;

        async fn recv_until<T>(
            events: &mut crate::matrix::MatrixEventRx,
            step: &str,
            mut pick: impl FnMut(MatrixEvent) -> Option<T>,
        ) -> T {
            tokio::time::timeout(Duration::from_secs(45), async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => {
                            panic!("worker error: {err}")
                        }
                        other => {
                            if let Some(found) = pick(other) {
                                return found;
                            }
                        }
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for server event: {step}"))
        }

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root =
            std::env::temp_dir().join(format!("matrix-rat-people-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.clone(),
            username: username.clone(),
            password: password.clone().into(),
        });
        let own_id = recv_until(&mut events, "login", |e| match e {
            MatrixEvent::LoggedIn { user_id } => Some(user_id),
            _ => None,
        })
        .await;

        let bob = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat people test")
            .send()
            .await
            .unwrap();
        let bob_id = bob.user_id().unwrap().to_string();

        // Wait for initial profile sync so our subsequent updates have a clean baseline.
        let _ = recv_until(&mut events, "initial own profile", |e| match e {
            MatrixEvent::OwnProfile(p) => Some(p),
            _ => None,
        })
        .await;

        // What a failed run must still take down: its room, which would keep bob and us in it
        // (later runs' shared-room look-ups would meet it, and past the bounded fallback
        // they are incomplete).
        let mut created: Option<String> = None;
        let cleanup_login = (homeserver.clone(), username.clone(), password.clone());
        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            let global_name = format!("Alice People {tag}");

            // 1. Set global display name and verify sync + plain-client lookup.
            handle.send(MatrixCmd::SetOwnDisplayName {
                name: Some(global_name.clone()),
            });
            recv_until(&mut events, "set display name result", |e| match e {
                MatrixEvent::OwnProfileResult {
                    what: OwnProfileAction::DisplayName,
                    result,
                } => {
                    result.expect("set display name");
                    Some(())
                }
                _ => None,
            })
            .await;
            recv_until(&mut events, "global display name synced", |e| match e {
                MatrixEvent::OwnProfile(p) if p.display_name.as_deref() == Some(&global_name) => {
                    Some(())
                }
                _ => None,
            })
            .await;

            // 2. Upload avatar picture, observe it from another account, then remove it.
            let mut png_bytes = Vec::new();
            crate::images::demo_picture(32, 20)
                .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
                .unwrap();
            let avatar_path = root.join("avatar.png");
            std::fs::write(&avatar_path, &png_bytes).unwrap();
            handle.send(MatrixCmd::SetOwnAvatar {
                metadata: Metadata::Keep,
                source: Source::Path(avatar_path),
            });
            recv_until(&mut events, "set avatar result", |e| match e {
                MatrixEvent::OwnProfileResult {
                    what: OwnProfileAction::Avatar,
                    result,
                } => {
                    result.expect("set avatar");
                    Some(())
                }
                _ => None,
            })
            .await;
            let uploaded_avatar = recv_until(&mut events, "avatar mxc synced", |e| match e {
                MatrixEvent::OwnProfile(p) => p.avatar,
                _ => None,
            })
            .await;
            let own_uid = UserId::parse(&own_id).unwrap();
            let bob_seen = bob.account().fetch_user_profile_of(&own_uid).await.unwrap();
            let (seen_name, seen_avatar) = extract_profile(&bob_seen);
            assert_eq!(seen_name.as_deref(), Some(global_name.as_str()));
            assert_eq!(seen_avatar.as_deref(), Some(uploaded_avatar.as_str()));

            handle.send(MatrixCmd::RemoveOwnAvatar);
            recv_until(&mut events, "remove avatar result", |e| match e {
                MatrixEvent::OwnProfileResult {
                    what: OwnProfileAction::RemoveAvatar,
                    result,
                } => {
                    result.expect("remove avatar");
                    Some(())
                }
                _ => None,
            })
            .await;
            recv_until(&mut events, "avatar removal synced", |e| match e {
                MatrixEvent::OwnProfile(p) if p.avatar.is_none() => Some(()),
                _ => None,
            })
            .await;

            // 3. Create a shared room, join Bob, test per-room display name + timeline live updates.
            handle.send(MatrixCmd::Manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat people {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            }));
            let room_id = recv_until(&mut events, "create room", |e| match e {
                MatrixEvent::Manage(ManageEvent::Opened { request: 1, result }) => {
                    Some(result.unwrap())
                }
                _ => None,
            })
            .await;
            created = Some(room_id.clone());
            handle.send(MatrixCmd::Manage(ManageCmd::Invite {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                share: true,
                despite: None,
            }));
            recv_until(&mut events, "invite bob", |e| match e {
                MatrixEvent::Manage(ManageEvent::Invited {
                    change: Change::Invite,
                    result,
                    ..
                }) => {
                    result.expect("invite bob");
                    Some(())
                }
                _ => None,
            })
            .await;
            let parsed_room = matrix_sdk::ruma::RoomId::parse(&room_id).unwrap();
            bob.join_room_by_id(&parsed_room).await.unwrap();

            // Wait until room details include Bob as joined.
            loop {
                handle.send(MatrixCmd::Manage(ManageCmd::Info {
                    room_id: room_id.clone(),
                }));
                let details = recv_until(&mut events, "room info poll bob", |e| match e {
                    MatrixEvent::Manage(ManageEvent::Info {
                        room_id: r,
                        result: Ok(d),
                    }) if r == room_id => Some(*d),
                    _ => None,
                })
                .await;
                if details
                    .members
                    .iter()
                    .any(|m| m.user_id == bob_id && !m.invited)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }

            // Set per-room name, send message, open room timeline -> message shows per-room name.
            let room_nick = format!("Alice Room {tag}");
            handle.send(MatrixCmd::Manage(ManageCmd::SetOwnName {
                room_id: room_id.clone(),
                name: Some(room_nick.clone()),
            }));
            recv_until(&mut events, "set room own name", |e| match e {
                MatrixEvent::Manage(ManageEvent::Done {
                    change: Change::OwnName,
                    result,
                    ..
                }) => {
                    result.expect("set room own name");
                    Some(())
                }
                _ => None,
            })
            .await;
            recv_until(&mut events, "room own name in OwnProfile", |e| match e {
                MatrixEvent::OwnProfile(p)
                    if p.effective_display_name(Some(&room_id)) == Some(room_nick.as_str()) =>
                {
                    Some(())
                }
                _ => None,
            })
            .await;

            handle.send(MatrixCmd::Manage(ManageCmd::Info {
                room_id: room_id.clone(),
            }));
            // Room info is a live view: an update worked out just before the name was set can
            // still arrive after it; the next one has the name.
            let info = recv_until(&mut events, "room info after SetOwnName", |e| match e {
                MatrixEvent::Manage(ManageEvent::Info {
                    room_id: r,
                    result: Ok(d),
                }) if r == room_id
                    && !d.members_loading
                    && d.own_display_name.as_deref() == Some(room_nick.as_str()) =>
                {
                    Some(*d)
                }
                _ => None,
            })
            .await;
            assert!(info.members.iter().any(|m| m.own && m.name == room_nick));

            handle.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });
            handle.send(MatrixCmd::Send {
                send: 0,
                room_id: room_id.clone(),
                message: Outgoing::Text {
                    plain: "hi under room nick".into(),
                    html: None,
                    mentions: None,
                },
                reply_to: None,
            });
            recv_until(
                &mut events,
                "timeline message under room nick",
                |e| match e {
                    MatrixEvent::Timeline {
                        room_id: r,
                        messages,
                        ..
                    } if r == room_id
                        && messages.iter().any(|m| {
                            m.own && m.body.contains("hi under room nick") && m.sender == room_nick
                        }) =>
                    {
                        Some(())
                    }
                    _ => None,
                },
            )
            .await;

            // Clear per-room name -> timeline live-refreshes back to global display name.
            handle.send(MatrixCmd::Manage(ManageCmd::SetOwnName {
                room_id: room_id.clone(),
                name: None,
            }));
            recv_until(&mut events, "clear room own name", |e| match e {
                MatrixEvent::Manage(ManageEvent::Done {
                    change: Change::OwnName,
                    result,
                    ..
                }) => {
                    result.expect("clear room own name");
                    Some(())
                }
                _ => None,
            })
            .await;
            recv_until(
                &mut events,
                "timeline message reverted to global name",
                |e| match e {
                    MatrixEvent::Timeline {
                        room_id: r,
                        messages,
                        ..
                    } if r == room_id
                        && messages.iter().any(|m| {
                            m.own
                                && m.body.contains("hi under room nick")
                                && m.sender == global_name
                        }) =>
                    {
                        Some(())
                    }
                    _ => None,
                },
            )
            .await;

            // A name in the room given on another device of ours: it comes only through the
            // sync, as a member event of ours (`follow_members`), and the details, our entry
            // in the member list and our messages take it.
            let elsewhere = format!("Alice Elsewhere {tag}");
            let other = Client::builder()
                .homeserver_url(&homeserver)
                .build()
                .await
                .unwrap();
            other
                .matrix_auth()
                .login_username(&username, &password)
                .initial_device_display_name("matrix-rat people test")
                .send()
                .await
                .unwrap();
            let mut renamed = RoomMemberEventContent::new(MembershipState::Join);
            renamed.displayname = Some(elsewhere.clone());
            other
                .send(
                    matrix_sdk::ruma::api::client::state::send_state_event::v3::Request::new(
                        parsed_room.clone(),
                        &*own_uid,
                        &renamed,
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
            let _ = other.logout().await;
            // Both, in either order: our messages are shown anew as soon as the name is
            // noted, the details after a look at the room.
            let (mut info, mut messages_renamed) = (None, false);
            while info.is_none() || !messages_renamed {
                let seen = recv_until(
                    &mut events,
                    "the name from elsewhere in the room info and the timeline",
                    |e| match e {
                        MatrixEvent::Manage(ManageEvent::Info {
                            room_id: r,
                            result: Ok(d),
                        }) if r == room_id
                            && !d.members_loading
                            && d.own_display_name.as_deref() == Some(elsewhere.as_str()) =>
                        {
                            Some(Some(*d))
                        }
                        MatrixEvent::Timeline {
                            room_id: r,
                            messages,
                            ..
                        } if r == room_id
                            && messages.iter().any(|m| {
                                m.own
                                    && m.body.contains("hi under room nick")
                                    && m.sender == elsewhere
                            }) =>
                        {
                            Some(None)
                        }
                        _ => None,
                    },
                )
                .await;
                match seen {
                    Some(details) => info = Some(details),
                    None => messages_renamed = true,
                }
            }
            let info = info.expect("room info with the name from elsewhere");
            assert!(info.members.iter().any(|m| m.own && m.name == elsewhere));

            // 4. FetchUserProfile returns Bob's shared room + room member details.
            handle.send(MatrixCmd::FetchUserProfile {
                request: 42,
                user_id: bob_id.clone(),
                room_id: Some(room_id.clone()),
            });
            let profile = recv_until(&mut events, "fetch bob profile", |e| match e {
                MatrixEvent::UserProfile {
                    request: 42,
                    result,
                } => Some(result.unwrap()),
                _ => None,
            })
            .await;
            assert_eq!(profile.user_id, bob_id);
            assert!(profile.shared_rooms.iter().any(|r| r.room_id == room_id));
            assert!(
                profile
                    .room_member
                    .member()
                    .is_some_and(|m| m.user_id == bob_id)
            );

            // 5. Verify action initiates a cross-user verification request cleanly.
            handle.send(MatrixCmd::Verification(VerifyCmd::RequestUser {
                user_id: bob_id.clone(),
            }));
            let flow = recv_until(&mut events, "verification event for bob", |e| match e {
                MatrixEvent::Verification(v) if !v.own && v.peer == bob_id => Some(v.flow),
                _ => None,
            })
            .await;
            handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
                flow,
                answer: Answer::Cancel,
            }));

            // 6. Fresh session without opening the room still discovers shared_rooms via bounded fallback.
            handle.send(MatrixCmd::Logout);
            recv_until(&mut events, "logout session 1", |e| match e {
                MatrixEvent::NeedLogin { .. } => Some(()),
                _ => None,
            })
            .await;
            handle.send(MatrixCmd::Shutdown);
            while events.recv().await.is_some() {}

            let paths2 = Paths {
                config_dir: root.join("config2"),
                data_dir: root.join("data2"),
                log_dir: root.join("log2"),
                runtime_dir: root.join("run2"),
                profile: "it2".into(),
            };
            paths2.create_dirs().unwrap();
            let (handle2, mut events2) = spawn(paths2);
            handle2.send(MatrixCmd::LoginPassword {
                homeserver,
                username,
                password: password.into(),
            });
            recv_until(&mut events2, "login session 2", |e| match e {
                MatrixEvent::LoggedIn { .. } => Some(()),
                _ => None,
            })
            .await;
            recv_until(&mut events2, "room list sees shared room", |e| match e {
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => Some(()),
                _ => None,
            })
            .await;
            // Each look-up checks at most SHARED_ROOM_MAX_SYNCS rooms whose members are not
            // loaded and says when it stopped short; small rooms keep their member lists, and
            // fallback membership answers are remembered in SharedRoomChecks, so asking again
            // advances past already-checked rooms. The test accounts collect joined rooms over
            // runs, so a second or third ask can be needed.
            let mut seen = Vec::new();
            let mut found = false;
            for request in 43..46 {
                handle2.send(MatrixCmd::FetchUserProfile {
                    request,
                    user_id: bob_id.clone(),
                    room_id: None,
                });
                let profile2 = recv_until(
                    &mut events2,
                    "fetch bob profile in fresh session",
                    |e| match e {
                        MatrixEvent::UserProfile { request: r, result } if r == request => {
                            Some(result.unwrap())
                        }
                        _ => None,
                    },
                )
                .await;
                found = profile2.shared_rooms.iter().any(|r| r.room_id == room_id);
                seen.push((
                    profile2.shared_rooms.len(),
                    profile2.shared_rooms_incomplete,
                ));
                if found || !profile2.shared_rooms_incomplete {
                    break;
                }
            }
            // Shown when the test fails: what each ask found (no ids).
            assert!(
                found,
                "fresh session, (shared, incomplete) per ask: {seen:?}"
            );

            // Clean up.
            let _ = bob.get_room(&parsed_room).unwrap().leave().await;
            let _ = bob.logout().await;
            handle2.send(MatrixCmd::SetOwnDisplayName { name: None });
            let _ = recv_until(&mut events2, "cleanup clear display name", |e| match e {
                MatrixEvent::OwnProfileResult {
                    what: OwnProfileAction::DisplayName,
                    ..
                } => Some(()),
                _ => None,
            })
            .await;
            handle2.send(MatrixCmd::Manage(ManageCmd::Leave {
                room_id: room_id.clone(),
            }));
            let _ = recv_until(&mut events2, "cleanup leave room", |e| match e {
                MatrixEvent::Manage(_) => Some(()),
                _ => None,
            })
            .await;
            handle2.send(MatrixCmd::Logout);
            recv_until(&mut events2, "cleanup logout", |e| match e {
                MatrixEvent::NeedLogin { .. } => Some(()),
                _ => None,
            })
            .await;
            handle2.send(MatrixCmd::Shutdown);
            while events2.recv().await.is_some() {}
        })
        .catch_unwind()
        .await;

        if let Err(payload) = outcome {
            if let Some(room_id) = created
                .as_deref()
                .and_then(|r| OwnedRoomId::try_from(r).ok())
            {
                if let Some(room) = bob.get_room(&room_id) {
                    let _ = room.leave().await;
                }
                let (homeserver, username, password) = cleanup_login;
                if let Ok(alice) = Client::builder().homeserver_url(&homeserver).build().await
                    && alice
                        .matrix_auth()
                        .login_username(&username, &password)
                        .initial_device_display_name("matrix-rat people test clean-up")
                        .send()
                        .await
                        .is_ok()
                {
                    if let Ok(room) = alice.join_room_by_id(&room_id).await {
                        let _ = room.leave().await;
                        let _ = room.forget().await;
                    }
                    let _ = alice.logout().await;
                }
            }
            let _ = bob.logout().await;
            let _ = std::fs::remove_dir_all(&root);
            std::panic::resume_unwind(payload);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// Panics inside `people` fetch and own-profile mutation tasks
    /// emit their error replies so User Info and Own Profile modals never wedge busy.
    #[tokio::test]
    async fn panicking_people_tasks_emit_error_fallbacks() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        super::run_guarded_profile_fetch(21, tx.clone(), async {
            panic!("synthetic profile fetch panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::UserProfile {
                request: 21,
                result: Err(_),
            })
        ));

        for (label, what, msg) in [
            (
                "people::set_display_name",
                OwnProfileAction::DisplayName,
                "Could not update your display name.",
            ),
            (
                "people::set_avatar",
                OwnProfileAction::Avatar,
                "Could not update your profile picture.",
            ),
            (
                "people::remove_avatar",
                OwnProfileAction::RemoveAvatar,
                "Could not remove your profile picture.",
            ),
        ] {
            super::run_guarded_own_profile_action(label, what.clone(), msg, tx.clone(), async {
                panic!("synthetic own profile panic");
            })
            .await;
            assert!(matches!(
                rx.try_recv(),
                Ok(MatrixEvent::OwnProfileResult {
                    what: got,
                    result: Err(_),
                }) if got == what
            ));
        }
    }
}
