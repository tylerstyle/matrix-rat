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
use matrix_sdk::{Client, Room, RoomMemberships, RoomState, SendOutsideWasm};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{Notify, watch};

use super::MatrixEvent;
use super::answer::answer;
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
        let own_room_names = self.own_room_names.clone();
        let shared_cooldown = self.shared_cooldown.clone();
        let shared_checks = self.shared_checks.clone();
        let left = self.left.clone();
        self.tasks.spawn(answer(
            "people::fetch_user_profile",
            self.events.clone(),
            move |result| MatrixEvent::UserProfile { request, result },
            Err("Could not load that profile.".to_owned()),
            async move {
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
            },
        ));
    }

    pub fn set_display_name(&mut self, name: Option<String>) {
        let client = self.client.clone();
        self.change_own(
            OwnProfileAction::DisplayName,
            "Could not update your display name.",
            async move { set_display_name(&client, name).await },
        );
    }

    pub fn set_avatar(&mut self, source: Source, metadata: Metadata) {
        let client = self.client.clone();
        self.change_own(
            OwnProfileAction::Avatar,
            "Could not update your profile picture.",
            async move { set_avatar(&client, source, metadata).await },
        );
    }

    pub fn remove_avatar(&mut self) {
        let client = self.client.clone();
        self.change_own(
            OwnProfileAction::RemoveAvatar,
            "Could not remove your profile picture.",
            async move { remove_avatar(&client).await },
        );
    }

    /// Does `work`, the change `what` of the own profile, and tells what came of it (`panicked`
    /// after a panic). The profile is looked at again once it is changed.
    fn change_own(
        &mut self,
        what: OwnProfileAction,
        panicked: &str,
        work: impl Future<Output = Result<(), String>> + SendOutsideWasm + 'static,
    ) {
        self.reap();
        let poke = self.sync_poke.clone();
        self.tasks.spawn(answer(
            "people::change_own",
            self.events.clone(),
            move |result| MatrixEvent::OwnProfileResult { what, result },
            Err(panicked.to_owned()),
            async move {
                let result = work.await;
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
    let verify_fut = lookup_verify_status(client, &cooldown.door, &parsed);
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

/// How the person stands, and with which identity. Not known where the server would have to say it and
/// does not, or is not asked, as the write fence of `door` is up.
pub(super) async fn lookup_verify_status(
    client: &Client,
    door: &Door,
    target: &UserId,
) -> (UserVerifyStatus, Option<IdentityKey>) {
    let enc = client.encryption();
    let existing = match enc.get_user_identity(target).await {
        Ok(Some(identity)) => Some(identity),
        Ok(None) => match door.ask_for_identity(client, target, KEYS_TIMEOUT).await {
            Ok(asked) => asked,
            Err(_) => return (UserVerifyStatus::Unknown, None),
        },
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
pub(super) mod tests;
