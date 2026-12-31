//! Gathering the details of a room for as long as its info is open: from the store at once, from
//! the server where the store does not have them, and again whenever something changes. The member
//! list is most of it. Also what the user may do in a room, which the room list wants to know, too.

use super::actions::notification_mode_as;
use super::commands::ManageEvent;
use super::details::{
    MemberRole, NotifyLevel, RoomDetails, RoomHistory, RoomJoinRule, RoomKnockRequest, RoomMember,
    RoomPermissions, RoomRetention, RoomSettingsPower,
};
use super::{LARGE_ROOM, LARGE_ROOM_REFETCH, MAX_MEMBERS, MEMBERS_TIMEOUT, failed, leaving, room};
use crate::matrix::access::KnownRules;
use crate::matrix::direct::Door;
use crate::matrix::invite::PastMessages;
use crate::matrix::requests::STEP;
use crate::matrix::spaces::SpaceDetails;
use crate::matrix::{MatrixEvent, on_server};
use crate::model::RoomPower;
use crate::rt;
use crate::text::{sanitize, sanitize_line, truncate};
use crate::time::Instant;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use matrix_sdk::notification_settings::{NotificationSettings, RoomNotificationMode};
use matrix_sdk::ruma::api::client::membership::get_member_events;
use matrix_sdk::ruma::api::client::room::aliases::v3::Request as AliasesRequest;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::member::{MembershipState, RoomMemberEvent};
use matrix_sdk::ruma::events::room::power_levels::{RoomPowerLevels, UserPowerLevel};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{Int, OwnedUserId, RoomId, UInt, UserId};
use matrix_sdk::{Client, Room, RoomMemberships, RoomState};
use matrix_sdk_ui::spaces::SpaceService;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::matrix) enum MemberStatus {
    Joined,
    Invited,
    Banned,
}

type EntryStatus = MemberStatus;

/// One person in the room, before roles are worked out.
#[derive(Clone, PartialEq, Eq)]
struct Entry {
    user: OwnedUserId,
    name: String,
    display_name: Option<String>,
    status: EntryStatus,
}

pub(in crate::matrix) async fn power_for_room(room: &Room) -> RoomPower {
    if room.state() != RoomState::Joined {
        return RoomPower::default();
    }
    // Not by the defaults, which hold only where the room says so.
    match room.power_levels().await {
        Ok(levels) => room_power(&levels, room.own_user_id()),
        Err(_) => RoomPower::default(),
    }
}

/// What `own` may do by these power levels.
fn room_power(pl: &RoomPowerLevels, own: &UserId) -> RoomPower {
    let own_pl = pl.for_user(own);
    let own_is_creator = matches!(own_pl, UserPowerLevel::Infinite);
    let own_level = match own_pl {
        UserPowerLevel::Infinite => i64::MAX,
        UserPowerLevel::Int(v) => i64::from(v),
        _ => 0,
    };
    let creators = pl
        .rules
        .privileged_creators
        .as_ref()
        .map(|list| list.iter().map(|u| u.to_string()).collect())
        .unwrap_or_default();
    let member_levels = pl
        .users
        .iter()
        .map(|(u, lvl)| (u.to_string(), i64::from(*lvl)))
        .collect();
    RoomPower {
        levels_known: true,
        own_level,
        own_is_creator,
        can_redact_other: pl.user_can_redact_event_of_other(own),
        can_ban: pl.user_can_ban(own),
        can_unban: pl.user_can_unban(own),
        can_kick: pl.user_can_kick(own),
        can_pin: pl.user_can_send_state(own, StateEventType::RoomPinnedEvents),
        can_change_roles: pl.user_can_send_state(own, StateEventType::RoomPowerLevels),
        can_invite: pl.user_can_invite(own),
        can_rename: pl.user_can_send_state(own, StateEventType::RoomName),
        can_set_topic: pl.user_can_send_state(own, StateEventType::RoomTopic),
        users_default: i64::from(pl.users_default),
        creators,
        member_levels,
    }
}

pub(in crate::matrix) async fn emit_room_power(events: &crate::matrix::MatrixEventTx, room: &Room) {
    let power = power_for_room(room).await;
    let _ = events.send(MatrixEvent::RoomPower {
        room_id: room.room_id().to_string(),
        power,
    });
}

/// The member list as the watcher holds it between looks at the room.
#[derive(Default)]
struct MemberList {
    entries: Vec<Entry>,
    /// `entries` is a complete snapshot of the room (not lazy-loaded, waiting,
    /// partial, or stale after an error).
    complete: bool,
    /// The room's counts when `entries` was last read from the store.
    counts: Option<(u64, u64)>,
    /// Counts the server's own list did not match either (or could not be had for):
    /// no use asking again until they change.
    gave_up: Option<(u64, u64)>,
    asked: Option<Instant>,
    error: Option<String>,
    /// `entries` with roles, sorted, and what it was made from. Made again, it is a new
    /// `Arc`: the same one means the same list, without comparing the people.
    shown: Arc<Vec<RoomMember>>,
    shown_from: Option<(Vec<Entry>, Option<RoomPowerLevels>)>,
}

impl MemberList {
    /// Whether the list can stand for the room we are in: as many joined and invited
    /// people as the room says it has, and we among the joined. A list without us is
    /// not the room's even when the counts match: a room just joined, before a sync has
    /// brought it, has no member stored and counts of (0, 0), which agree, and the list
    /// would wait for that sync, however late it comes.
    fn agrees(&self, (joined, invited): (u64, u64), own: &UserId) -> bool {
        entries_agree(&self.entries, (joined, invited))
            && self
                .entries
                .iter()
                .any(|entry| entry.user == own && entry.status == EntryStatus::Joined)
    }

    /// Fills the details' admin count, error, and (once the list is complete) counts so
    /// the header never disagrees with the people shown. The people themselves are
    /// [`Self::shown`], which goes with the details when they are sent (see `Sent`).
    fn apply(
        &mut self,
        current: &mut RoomDetails,
        levels: Option<&RoomPowerLevels>,
        own: &UserId,
        own_name: Option<Option<String>>,
    ) {
        if let Some(cached) = own_name {
            let synced_name = cached.clone().unwrap_or_else(|| own.localpart().to_owned());
            for entry in &mut self.entries {
                if entry.user == own {
                    entry.name.clone_from(&synced_name);
                    entry.display_name.clone_from(&cached);
                }
            }
        } else if current.own_display_name.is_none() {
            current.own_display_name = self
                .entries
                .iter()
                .find(|entry| entry.user == own && entry.status == EntryStatus::Joined)
                .and_then(|entry| entry.display_name.clone());
        }
        current.admin_count = self
            .present(levels, own)
            .iter()
            .filter(|m| !m.invited && !m.banned && m.role >= MemberRole::Admin)
            .count();
        current.members_error.clone_from(&self.error);
        if self.complete && !current.members_loading && !current.members_partial {
            (current.joined, current.invited) = entry_counts(&self.entries);
        }
    }

    /// The list for the screen. Roles and sorting are only redone when the people or
    /// the power levels changed (the room is looked at again on every change of it).
    fn present(&mut self, levels: Option<&RoomPowerLevels>, own: &UserId) -> &Arc<Vec<RoomMember>> {
        let fresh = matches!(&self.shown_from, Some((entries, made_with))
            if *entries == self.entries && same_levels(made_with.as_ref(), levels));
        if !fresh {
            self.shown = Arc::new(present(&self.entries, levels, own));
            self.shown_from = Some((self.entries.clone(), levels.cloned()));
        }
        &self.shown
    }
}

/// Whether two sets of power levels give everyone the same role and the same rights
/// over the others, which is what the member list shows. (`RoomPowerLevels` cannot be
/// compared as a whole. The notification levels are left out: no member's entry
/// depends on them.)
fn same_levels(a: Option<&RoomPowerLevels>, b: Option<&RoomPowerLevels>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.ban == b.ban
                && a.kick == b.kick
                && a.invite == b.invite
                && a.redact == b.redact
                && a.events == b.events
                && a.events_default == b.events_default
                && a.state_default == b.state_default
                && a.users == b.users
                && a.users_default == b.users_default
                && a.rules.privileged_creators == b.rules.privileged_creators
        }
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// What the details watcher last sent: the details without their member list, and
/// the list apart, as [`MemberList::shown`] was then. While neither changes, nothing
/// is sent, and telling so takes no copy and no comparison of the people.
#[derive(Default)]
struct Sent {
    details: Option<RoomDetails>,
    members: Option<Arc<Vec<RoomMember>>>,
}

impl Sent {
    /// Whether `current` (without members) and `members` differ from what was sent.
    fn differs(&self, current: &RoomDetails, members: &Arc<Vec<RoomMember>>) -> bool {
        self.details.as_ref() != Some(current)
            || !self
                .members
                .as_ref()
                .is_some_and(|sent| Arc::ptr_eq(sent, members) || sent == members)
    }

    /// The details to send, with their members; remembers them as sent.
    fn take(&mut self, current: &RoomDetails, members: &Arc<Vec<RoomMember>>) -> RoomDetails {
        self.details = Some(current.clone());
        self.members = Some(members.clone());
        RoomDetails {
            members: members.to_vec(),
            ..current.clone()
        }
    }
}

fn entry_counts(entries: &[Entry]) -> (u64, u64) {
    let mut joined = 0;
    let mut invited = 0;
    for entry in entries {
        match entry.status {
            EntryStatus::Joined => joined += 1,
            EntryStatus::Invited => invited += 1,
            EntryStatus::Banned => {}
        }
    }
    (joined, invited)
}

/// Whether a list has as many joined and invited people as the room says it has.
fn entries_agree(entries: &[Entry], counts: (u64, u64)) -> bool {
    entry_counts(entries) == counts
}

pub(in crate::matrix) fn role(level: UserPowerLevel) -> MemberRole {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma UserPowerLevel"
    )]
    match level {
        UserPowerLevel::Infinite => MemberRole::Owner,
        UserPowerLevel::Int(level) if level >= Int::from(100) => MemberRole::Admin,
        UserPowerLevel::Int(level) if level >= Int::from(50) => MemberRole::Moderator,
        _ => MemberRole::User,
    }
}

pub(in crate::matrix) fn numeric_level(level: UserPowerLevel) -> i64 {
    match level {
        UserPowerLevel::Infinite => i64::MAX,
        UserPowerLevel::Int(level) => i64::from(level),
        _ => 0,
    }
}

pub(in crate::matrix) fn build_member(
    user: &UserId,
    name: &str,
    status: MemberStatus,
    levels: Option<&RoomPowerLevels>,
    own: &UserId,
) -> RoomMember {
    let level = levels.map_or(UserPowerLevel::Int(0.into()), |l| l.for_user(user));
    let invited = status == EntryStatus::Invited;
    let banned = status == EntryStatus::Banned;
    let not_self = user != own;
    RoomMember {
        user_id: sanitize_line(user.as_str()),
        name: sanitize_line(name),
        role: role(level),
        power_level: numeric_level(level),
        invited,
        banned,
        own: user == own,
        removable: !banned && not_self && levels.is_some_and(|l| l.user_can_kick_user(own, user)),
        bannable: !banned && not_self && levels.is_some_and(|l| l.user_can_ban_user(own, user)),
        unbannable: banned && not_self && levels.is_some_and(|l| l.user_can_unban_user(own, user)),
        role_editable: !banned
            && !invited
            && levels.is_some_and(|l| l.user_can_change_user_power_level(own, user)),
    }
}

/// Roles and order: joined, invited, then banned; highest role first, then by name.
fn present(entries: &[Entry], levels: Option<&RoomPowerLevels>, own: &UserId) -> Vec<RoomMember> {
    let mut members: Vec<RoomMember> = entries
        .iter()
        .map(|entry| build_member(&entry.user, &entry.name, entry.status, levels, own))
        .collect();
    members.sort_by_cached_key(|member| {
        let bucket = if member.banned {
            2u8
        } else if member.invited {
            1
        } else {
            0
        };
        (
            bucket,
            std::cmp::Reverse(member.role),
            std::cmp::Reverse(member.power_level),
            member.name.to_lowercase(),
            member.user_id.clone(),
        )
    });
    members
}

/// The members the store knows. The sync only brings the ones it thinks are needed,
/// so this can be behind the room's own counts.
async fn stored_members(room: &Room) -> Result<Vec<Entry>, String> {
    let wanted = RoomMemberships::JOIN | RoomMemberships::INVITE | RoomMemberships::BAN;
    let members = room.members_no_sync(wanted).await.map_err(|err| {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not read the room's members");
        "The member list could not be read.".to_owned()
    })?;
    Ok(members
        .iter()
        .filter_map(|member| {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "foreign ruma MembershipState"
            )]
            let status = match *member.membership() {
                MembershipState::Join => EntryStatus::Joined,
                MembershipState::Invite => EntryStatus::Invited,
                MembershipState::Ban => EntryStatus::Banned,
                _ => return None,
            };
            let display_name = member
                .display_name()
                .map(sanitize_line)
                .filter(|s| !crate::text::is_blank(s));
            Some(Entry {
                user: member.user_id().to_owned(),
                name: member.name().to_owned(),
                display_name,
                status,
            })
        })
        .collect())
}

/// The member list as the server has it now. Asked for directly and kept out of the
/// SDK's store on purpose: a full reload there makes the SDK throw away the room's
/// outgoing encryption session, which is too high a price for looking at a list.
struct ServerMembers {
    entries: Vec<Entry>,
    knocks: Vec<RawKnock>,
}

fn parse_member_events(chunk: &[Raw<RoomMemberEvent>]) -> ServerMembers {
    let mut entries = Vec::new();
    let mut knocks = Vec::new();
    for raw in chunk {
        // One event the server got wrong does not cost the rest of the list.
        let Ok(event) = raw.deserialize() else {
            continue;
        };
        let user = event.state_key().to_owned();
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "foreign ruma MembershipState"
        )]
        let status = match event.membership() {
            MembershipState::Join => EntryStatus::Joined,
            MembershipState::Invite => EntryStatus::Invited,
            MembershipState::Ban => EntryStatus::Banned,
            MembershipState::Knock => {
                let (ts, display_name, reason) = match event.as_original() {
                    Some(orig) => (
                        Some(orig.origin_server_ts.get()),
                        orig.content.displayname.as_deref(),
                        orig.content.reason.as_deref(),
                    ),
                    None => (None, None, None),
                };
                knocks.push(raw_knock(ts, user, display_name, reason));
                continue;
            }
            _ => continue,
        };
        let display_name = event
            .as_original()
            .and_then(|e| e.content.displayname.as_deref())
            .map(sanitize_line)
            .filter(|s| !crate::text::is_blank(s));
        let name = event
            .as_original()
            .and_then(|event| event.content.displayname.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| user.localpart().to_owned());
        entries.push(Entry {
            user,
            name,
            display_name,
            status,
        });
    }
    sort_raw_knocks(&mut knocks);
    ServerMembers { entries, knocks }
}

async fn fetch_member_events(
    client: &Client,
    room: &Room,
    membership: Option<MembershipState>,
) -> Result<ServerMembers, String> {
    let mut request = get_member_events::v3::Request::new(room.room_id().to_owned());
    request.membership = membership;
    let response = rt::timeout(MEMBERS_TIMEOUT, client.send(request))
        .await
        .map_err(|_| "The member list took too long to arrive.".to_owned())?
        .map_err(|err| failed("load the member list", &err.into()).could_not())?;
    Ok(parse_member_events(&response.chunk))
}

async fn server_members(client: &Client, room: &Room) -> Result<ServerMembers, String> {
    fetch_member_events(client, room, None).await
}

/// Who is in `room` or invited, as the server says it now. `None` if it does not, or sends a list
/// that lacks us, which is none.
async fn people_now(client: &Client, room: &Room) -> Option<Vec<OwnedUserId>> {
    let members = rt::timeout(STEP, server_members(client, room)).await;
    let entries = members.ok()?.ok()?.entries.into_iter();
    let there = entries.filter(|entry| match entry.status {
        EntryStatus::Joined | EntryStatus::Invited => true,
        EntryStatus::Banned => false,
    });
    let there: Vec<_> = there.map(|entry| entry.user).collect();
    there
        .iter()
        .any(|id| id == room.own_user_id())
        .then_some(there)
}

/// Who is in `room` or invited, beside us, to do `what` with them.
///
/// Also where the store's list counts as whole the server is asked: who was invited a moment ago
/// is not on it before the sync has told of them. Without an answer that list has to do.
pub(super) async fn others_in(
    client: &Client,
    room: &Room,
    door: &Door,
    what: &'static str,
) -> Result<Vec<String>, String> {
    let ask = room.are_members_synced() && room.active_members_count() <= MAX_MEMBERS;
    let now = if ask {
        people_now(client, room).await
    } else {
        None
    };
    let there = match now {
        Some(there) => there,
        None => {
            // (This asks the server if the store's list does not count as whole.)
            let loaded = door.load_members(room, MEMBERS_TIMEOUT).await;
            loaded.map_err(|unsaid| unsaid.told(what))?;
            let members = room.members_no_sync(RoomMemberships::ACTIVE).await;
            let members = members.map_err(|err| failed(what, &err).could_not())?;
            members.iter().map(|m| m.user_id().to_owned()).collect()
        }
    };
    let others = there.iter().filter(|&id| id != room.own_user_id());
    Ok(others.map(ToString::to_string).collect())
}

async fn server_knocks(client: &Client, room: &Room) -> Result<Vec<RawKnock>, String> {
    fetch_member_events(client, room, Some(MembershipState::Knock))
        .await
        .map(|s| s.knocks)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RawKnock {
    timestamp: u64,
    user: OwnedUserId,
    name: String,
    reason: Option<String>,
}

fn raw_knock(
    timestamp: Option<UInt>,
    user: OwnedUserId,
    display_name: Option<&str>,
    reason: Option<&str>,
) -> RawKnock {
    let name = display_name
        .map(sanitize_line)
        .filter(|s| !crate::text::is_blank(s))
        .unwrap_or_else(|| sanitize_line(user.localpart()));
    let reason = reason
        .map(|r| crate::text::truncate(sanitize_line(r).trim(), crate::model::Deletion::REASON_MAX))
        .filter(|s| !s.is_empty());
    RawKnock {
        timestamp: timestamp.map_or(0, u64::from),
        user,
        name,
        reason,
    }
}

fn sort_raw_knocks(knocks: &mut [RawKnock]) {
    knocks.sort_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.user.cmp(&b.user))
    });
}

/// Everything about the room but its members.
async fn stored_knocks(room: &Room) -> Vec<RawKnock> {
    let Ok(members) = room.members_no_sync(RoomMemberships::KNOCK).await else {
        return Vec::new();
    };
    let mut out: Vec<RawKnock> = members
        .into_iter()
        .map(|m| {
            raw_knock(
                m.event().timestamp(),
                m.user_id().to_owned(),
                m.display_name(),
                m.event().reason(),
            )
        })
        .collect();
    sort_raw_knocks(&mut out);
    out
}

fn build_knock_requests(
    raw: &[RawKnock],
    levels: Option<&RoomPowerLevels>,
    own: &UserId,
) -> Vec<RoomKnockRequest> {
    raw.iter()
        .filter_map(|k| {
            let not_self = k.user != own;
            let acceptable = not_self && levels.is_some_and(|l| l.user_can_invite(own));
            let declinable = not_self && levels.is_some_and(|l| l.user_can_kick_user(own, &k.user));
            let bannable = not_self && levels.is_some_and(|l| l.user_can_ban_user(own, &k.user));
            (acceptable || declinable || bannable).then(|| RoomKnockRequest {
                user_id: sanitize_line(k.user.as_str()),
                name: k.name.clone(),
                reason: k.reason.clone(),
                acceptable,
                declinable,
                bannable,
            })
        })
        .collect()
}

/// `own_name`: our name in the room as `OwnRoomNames` has it, if it knows the room.
pub(super) async fn head(
    room: &Room,
    door: &Door,
    notify_settings: &NotificationSettings,
    levels: Option<&RoomPowerLevels>,
    own_name: Option<Option<String>>,
    raw_knocks: &[RawKnock],
) -> RoomDetails {
    let joined = room.state() == RoomState::Joined;
    let own = room.own_user_id();
    let can = |check: &dyn Fn(&RoomPowerLevels) -> bool| levels.is_some_and(check);
    let name = crate::matrix::names::room_name(room).await;
    let encrypted = if joined {
        on_server::encrypted(room, door).await
    } else {
        None
    };
    // With the encryption just looked up (from the server, if the store did not know it).
    let notify = match notification_mode_as(notify_settings, room, encrypted).await {
        Some(RoomNotificationMode::AllMessages) => Some(NotifyLevel::All),
        Some(RoomNotificationMode::MentionsAndKeywordsOnly) => Some(NotifyLevel::Mentions),
        Some(RoomNotificationMode::Mute) => Some(NotifyLevel::Mute),
        None => None,
    };
    // The store knows all of this by now, unless the encryption could not be found out.
    let newcomers_read_past = encrypted.is_some()
        && !room.is_space()
        && matches!(
            crate::matrix::invite::past_messages(room, door).await,
            PastMessages::Shareable | PastMessages::Open
        );
    let own_pl = levels.map(|l| l.for_user(own));
    let own_is_creator = matches!(own_pl, Some(UserPowerLevel::Infinite));
    let own_power_level = own_pl.map_or(0, numeric_level);
    let own_display_name = if joined {
        if let Some(cached) = own_name {
            cached
        } else {
            room.get_member_no_sync(own)
                .await
                .ok()
                .flatten()
                .and_then(|member| member.display_name().map(sanitize_line))
                .filter(|name| !crate::text::is_blank(name))
        }
    } else {
        None
    };
    let canonical_alias = room.canonical_alias().map(|a| sanitize_line(a.as_str()));
    let alt_aliases: Vec<String> = room
        .alt_aliases()
        .into_iter()
        .map(|a| sanitize_line(a.as_str()))
        .collect();
    RoomDetails {
        name: sanitize_line(&name),
        topic: sanitize(room.topic().unwrap_or_default().trim()),
        alias: canonical_alias
            .clone()
            .or_else(|| alt_aliases.first().cloned()),
        avatar_url: room
            .avatar_url()
            .and_then(|u| crate::matrix::safety::safe_mxc(&u)),
        own_display_name,
        encrypted,
        direct: room.is_direct().await.unwrap_or(false),
        joined: room.joined_members_count(),
        invited: room.invited_members_count(),
        favourite: room.is_favourite(),
        low_priority: room.is_low_priority(),
        notify,
        join_rule: room.join_rule().map(RoomJoinRule::from),
        known_rules: room.version().as_ref().and_then(KnownRules::of),
        history_visibility: joined.then(|| RoomHistory::from(room.history_visibility_or_default())),
        canonical_alias,
        alt_aliases,
        own_homeserver: Some(own.server_name().to_string()),
        settings_power: RoomSettingsPower::from_levels(levels, own),
        permissions: levels.map(RoomPermissions::from_levels).unwrap_or_default(),
        can_rename: can(&|levels| levels.user_can_send_state(own, StateEventType::RoomName)),
        can_set_topic: can(&|levels| levels.user_can_send_state(own, StateEventType::RoomTopic)),
        can_invite: can(&|levels| levels.user_can_invite(own)),
        own_power_level,
        own_is_creator,
        knock_requests: if joined {
            build_knock_requests(raw_knocks, levels, own)
        } else {
            Vec::new()
        },
        newcomers_read_past,
        tombstoned: room.is_tombstoned(),
        older_rooms: !leaving::older_rooms(room).is_empty(),
        version: room
            .version()
            .map(|version| truncate(&sanitize_line(version.as_str()), 32)),
        ..RoomDetails::default()
    }
}

async fn fetch_local_aliases(client: &Client, room: &Room) -> Result<Vec<String>, String> {
    let req = AliasesRequest::new(room.room_id().to_owned());
    let resp = rt::timeout(Duration::from_secs(5), client.send(req))
        .await
        .map_err(|_| "Asking for local room addresses took too long.".to_owned())?
        .map_err(|err| failed("list local addresses", &err.into()).could_not())?;
    let mut aliases: Vec<String> = resp
        .aliases
        .into_iter()
        .map(|a| sanitize_line(a.as_str()))
        .collect();
    aliases.sort();
    aliases.dedup();
    Ok(aliases)
}

/// What to do about the member list, given the room's counts.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The list is as long as the room says.
    Fine,
    /// Ask the server now.
    Ask,
    /// Ask the server, but not before this much time has passed.
    Wait(Duration),
    /// Too many to ask for; what is known here has to do.
    TooLarge,
    /// Asking did not help for these counts.
    GaveUp,
}

fn plan(
    agrees: bool,
    counts: (u64, u64),
    gave_up: Option<(u64, u64)>,
    since_asked: Option<Duration>,
) -> Plan {
    let total = counts.0 + counts.1;
    if agrees {
        Plan::Fine
    } else if total > MAX_MEMBERS {
        Plan::TooLarge
    } else if gave_up == Some(counts) {
        Plan::GaveUp
    } else {
        match since_asked {
            Some(since) if total > LARGE_ROOM && since < LARGE_ROOM_REFETCH => {
                Plan::Wait(LARGE_ROOM_REFETCH - since)
            }
            _ => Plan::Ask,
        }
    }
}

async fn joined_ancestor_space_names(
    client: &Client,
    space_service: &SpaceService,
    room_id: &RoomId,
    left: &crate::matrix::left::LeftRooms,
) -> Vec<String> {
    let Ok(ancestors) = rt::timeout(
        Duration::from_secs(5),
        space_service.joined_ancestors_of(room_id),
    )
    .await
    else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for ancestor_id in ancestors {
        if ancestor_id == room_id {
            continue;
        }
        let Some(space) = client.get_room(&ancestor_id) else {
            continue;
        };
        if space.state() != RoomState::Joined || left.gone(&space) {
            continue;
        }
        let raw = crate::matrix::names::room_display_name(&space);
        let name = sanitize_line(raw.trim());
        if crate::text::is_blank(&name) || names.contains(&name) {
            continue;
        }
        names.push(name);
    }
    names
}

/// Whether the server said that it has no rules for how long messages are kept (MSC1763).
///
/// The SDK remembers the rules, but not that there are none: without this every look at a room's
/// info would ask again. It holds for the session.
#[derive(Clone, Default)]
pub(super) struct NoRetention(Arc<AtomicBool>);

async fn fetch_effective_retention(
    client: &Client,
    room: &Room,
    none: &NoRetention,
) -> Option<RoomRetention> {
    if none.0.load(Ordering::Relaxed) {
        return None;
    }
    let asking = client.retention_configuration();
    let Ok(Ok(rules)) = rt::timeout(Duration::from_secs(10), asking).await else {
        return None;
    };
    let Some(rules) = rules else {
        none.0.store(true, Ordering::Relaxed);
        return None;
    };
    let content = room.effective_retention_with_server_config(&rules)?;
    let retention = RoomRetention {
        min_lifetime: content.min_lifetime(),
        max_lifetime: content.max_lifetime(),
    };
    (!retention.is_empty()).then_some(retention)
}

/// What [`watch()`] asks the server for, each by itself.
#[derive(Clone, Copy)]
enum Ask {
    /// The whole list of members, and who knocks with it.
    Members,
    Knocks,
    Aliases,
    Retention,
    /// The names of the rooms of a space.
    SpaceNames,
}

/// What came of an [`Ask`].
enum Answer {
    Members(Result<ServerMembers, String>),
    Knocks(Result<Vec<RawKnock>, String>),
    Aliases(Result<Vec<String>, String>),
    Retention(Option<RoomRetention>),
    /// The names, and the space as it is with them.
    SpaceNames(crate::matrix::spaces::Named, SpaceDetails),
}

async fn answered(
    ask: Ask,
    client: &Client,
    room: &Room,
    left: &crate::matrix::left::LeftRooms,
    no_retention: &NoRetention,
) -> Answer {
    match ask {
        Ask::Members => Answer::Members(server_members(client, room).await),
        Ask::Knocks => Answer::Knocks(server_knocks(client, room).await),
        Ask::Aliases => Answer::Aliases(fetch_local_aliases(client, room).await),
        Ask::Retention => {
            Answer::Retention(fetch_effective_retention(client, room, no_retention).await)
        }
        Ask::SpaceNames => {
            let names = crate::matrix::spaces::hierarchy_names(client, room).await;
            let space = crate::matrix::spaces::space_details(client, room, &names, left).await;
            Answer::SpaceNames(names, space)
        }
    }
}

/// The changes of `room`'s info for [`watch()`], polled only when they woke: an eyeball
/// subscriber, which keeps a waker on every poll that finds nothing new until the info
/// changes, so the watch's turns for a refresh or a postponed fetch left it one each
/// (`wakers`).
fn info_changes(
    room: &matrix_sdk::Room,
) -> crate::wakers::Woken<impl futures::Stream<Item = matrix_sdk::RoomInfo> + use<>> {
    crate::wakers::Woken::new(room.subscribe_info())
}

/// Sends the room's details: at once from what is known here, again with each answer of the
/// server that has something new to show, and then whenever something that is shown changes.
#[allow(clippy::too_many_arguments)]
pub(super) async fn watch(
    client: Client,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    mut refresh: watch::Receiver<u64>,
    own_room_names: crate::matrix::people::OwnRoomNames,
    notify_settings: NotificationSettings,
    left: crate::matrix::left::LeftRooms,
    space_service: Arc<SpaceService>,
    door: Door,
    no_retention: NoRetention,
) {
    let emit = |result: Result<RoomDetails, String>| {
        events
            .send(MatrixEvent::Manage(ManageEvent::Info {
                room_id: room_id.clone(),
                result: result.map(Box::new),
            }))
            .is_ok()
    };
    let room = match room(&client, &room_id) {
        Ok(room) => room,
        Err(err) => {
            emit(Err(err));
            return;
        }
    };
    let own = room.own_user_id().to_owned();
    let mut changes = info_changes(&room);
    // The notification level is not part of the room: it is in the account's push
    // rules, and a change of those (made here or arriving) is news of its own.
    let mut notify_changes = notify_settings.subscribe_to_changes();
    let mut notify_open = true;
    let mut list = MemberList::default();
    let mut knocks_loaded = false;
    let mut force_knocks = false;
    let mut raw_knocks: Vec<RawKnock> = Vec::new();
    let mut sent = Sent::default();
    let mut force_refresh = false;
    let mut local_aliases: Vec<String> = Vec::new();
    let mut local_aliases_error: Option<String> = None;
    let mut local_aliases_loaded = false;
    let mut force_aliases = false;
    let mut retention: Option<RoomRetention> = None;
    let mut retention_loaded = false;
    let mut force_retention = false;
    // For a space: the names the server gave for its rooms that this client is not in.
    let mut space_names = crate::matrix::spaces::Named::default();
    let mut space_names_loaded = false;
    let mut force_space_names = false;
    loop {
        if refresh.has_changed().unwrap_or(false) {
            force_refresh = true;
            force_aliases = true;
            force_knocks = true;
            force_retention = true;
            force_space_names = true;
        }
        refresh.borrow_and_update();
        // Looked at afresh every time: an invitation may have been accepted meanwhile.
        let state = room.state();
        // The room list tells of a room that is gone, but not of a space deeper than
        // the list of spaces goes: the view is told here. A room left here is gone too,
        // though a late answer can bring it back looking joined (see `crate::matrix::left`).
        if matches!(state, RoomState::Left | RoomState::Banned) || left.gone(&room) {
            let _ = events.send(MatrixEvent::Manage(ManageEvent::Gone {
                room_id: room_id.clone(),
            }));
            return;
        }
        let joined = state == RoomState::Joined;
        // Not arrived yet (just joined): the defaults meanwhile, and said so.
        let mut permissions_pending = false;
        let levels = if joined {
            let read = room.power_levels().await;
            permissions_pending = read.is_err();
            match read.ok() {
                Some(levels) => Some(levels),
                None => Some(room.power_levels_or_default().await),
            }
        } else {
            None
        };
        if joined && !knocks_loaded && raw_knocks.is_empty() {
            raw_knocks = stored_knocks(&room).await;
        } else if !joined {
            knocks_loaded = false;
            force_knocks = false;
            raw_knocks.clear();
            local_aliases.clear();
            local_aliases_error = None;
            local_aliases_loaded = false;
            force_aliases = false;
            retention = None;
            retention_loaded = false;
            force_retention = false;
        }
        // Our name in the room, looked at once for all that is sent this time round: the
        // details and our entry in the member list say the same of us, even when a member
        // event of ours lands meanwhile. One that lands asks for another look (see
        // `people::follow_members`), which sees it.
        let own_name = own_room_names.get(&room_id);
        let mut current = head(
            &room,
            &door,
            &notify_settings,
            levels.as_ref(),
            own_name.clone(),
            &raw_knocks,
        )
        .await;
        current.permissions_pending = permissions_pending;
        current.local_aliases = local_aliases.clone();
        current.local_aliases_error = local_aliases_error.clone();
        if joined {
            current.allow = crate::matrix::access::allowed(&client, &room, &left).await;
            current.in_spaces =
                joined_ancestor_space_names(&client, &space_service, room.room_id(), &left).await;
            current.image_packs = rt::timeout(
                Duration::from_secs(5),
                crate::matrix::emotes::room_stable_packs(&room),
            )
            .await
            .unwrap_or_default();
        }
        current.retention = retention;
        if joined && room.is_space() {
            current.space = Some(
                crate::matrix::spaces::space_details(&client, &room, &space_names, &left).await,
            );
        }
        let counts = (current.joined, current.invited);
        let mut wait = None;
        if joined {
            // The room's info changes with every message. The members are only read
            // again when their number changes, and never in rooms too large to list.
            let unread = list.counts.is_none();
            let too_large = counts.0 + counts.1 > MAX_MEMBERS;
            if unread || (list.counts != Some(counts) && !too_large) {
                list.counts = Some(counts);
                match stored_members(&room).await {
                    // A list that is behind does not replace one that was right.
                    Ok(entries) if unread || entries_agree(&entries, counts) => {
                        list.entries = entries;
                        list.error = None;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        list.error = Some(error);
                        list.complete = false;
                    }
                }
            }
            let since = list.asked.map(|at| at.elapsed());
            if force_refresh && !too_large {
                force_refresh = false;
                current.members_loading = true;
                list.complete = false;
            } else {
                force_refresh = false;
                match plan(list.agrees(counts, &own), counts, list.gave_up, since) {
                    Plan::Fine => {
                        list.error = None;
                        list.complete = true;
                    }
                    Plan::GaveUp => {}
                    Plan::TooLarge => {
                        current.members_partial = true;
                        list.complete = false;
                    }
                    Plan::Wait(time) => {
                        wait = Some(time);
                        list.complete = false;
                    }
                    Plan::Ask => {
                        current.members_loading = true;
                        list.complete = false;
                    }
                }
            }
        } else {
            force_refresh = false;
            list = MemberList::default();
        }
        list.apply(&mut current, levels.as_ref(), &own, own_name.clone());
        let ask = current.members_loading;
        let ask_knocks = joined && !ask && (!knocks_loaded || force_knocks);
        let ask_aliases = joined && (!local_aliases_loaded || force_aliases);
        let ask_retention = joined && (!retention_loaded || force_retention);
        // Only when a room of the space has no name: asking costs a request.
        let names_missing = current
            .space
            .as_ref()
            .is_some_and(crate::matrix::spaces::names_missing);
        if !names_missing {
            // The next one without a name is asked for, whatever was said of those before it.
            space_names_loaded = false;
            space_names.forget_error();
        }
        let ask_space_names = names_missing && (!space_names_loaded || force_space_names);
        force_knocks = false;
        force_aliases = false;
        force_retention = false;
        force_space_names = false;
        if sent.differs(&current, &list.shown) && !emit(Ok(sent.take(&current, &list.shown))) {
            return;
        }
        // All at once, and each is shown when it is there: a server that takes its time over one
        // of them, or never answers it, holds up none of the others.
        let mut asks = Vec::new();
        if ask {
            list.asked = Some(Instant::now());
            asks.push(Ask::Members);
        } else if ask_knocks {
            asks.push(Ask::Knocks);
        }
        if ask_aliases {
            asks.push(Ask::Aliases);
        }
        if ask_retention {
            asks.push(Ask::Retention);
        }
        if ask_space_names {
            asks.push(Ask::SpaceNames);
        }
        let mut answers: FuturesUnordered<_> = asks
            .into_iter()
            .map(|ask| answered(ask, &client, &room, &left, &no_retention))
            .collect();
        while let Some(answer) = answers.next().await {
            match answer {
                Answer::Members(members) => {
                    match members {
                        Ok(server) => {
                            list.entries = server.entries;
                            raw_knocks = server.knocks;
                            knocks_loaded = true;
                            list.error = None;
                            list.complete = true;
                            if !list.agrees(counts, &own) {
                                list.gave_up = Some(counts);
                            }
                        }
                        // What is shown stays; the reason goes next to it.
                        Err(error) => {
                            list.error = Some(error);
                            list.complete = false;
                            list.gave_up = Some(counts);
                        }
                    }
                    current.members_loading = false;
                    list.apply(&mut current, levels.as_ref(), &own, own_name.clone());
                    current.knock_requests =
                        build_knock_requests(&raw_knocks, levels.as_ref(), &own);
                }
                Answer::Knocks(knocks) => {
                    knocks_loaded = true;
                    if let Ok(knocks) = knocks {
                        raw_knocks = knocks;
                    }
                    current.knock_requests =
                        build_knock_requests(&raw_knocks, levels.as_ref(), &own);
                }
                Answer::Aliases(aliases) => {
                    local_aliases_loaded = true;
                    match aliases {
                        Ok(aliases) => {
                            local_aliases = aliases;
                            local_aliases_error = None;
                        }
                        Err(err) => local_aliases_error = Some(err),
                    }
                    current.local_aliases = local_aliases.clone();
                    current.local_aliases_error = local_aliases_error.clone();
                }
                Answer::Retention(found) => {
                    retention_loaded = true;
                    retention = found;
                    current.retention = found;
                }
                Answer::SpaceNames(names, space) => {
                    space_names_loaded = true;
                    space_names = names;
                    current.space = Some(space);
                }
            }
            if sent.differs(&current, &list.shown) && !emit(Ok(sent.take(&current, &list.shown))) {
                return;
            }
        }
        // Until the room changes, a moderation event or knock arrives, or a postponed fetch is due.
        let deadline = wait.map(|time| Instant::now() + time);
        let burst = tokio::select! {
            change = changes.next() => {
                if change.is_none() {
                    return;
                }
                true
            }
            changed = refresh.changed() => {
                if changed.is_err() {
                    return;
                }
                force_refresh = true;
                force_aliases = true;
                force_knocks = true;
                force_retention = true;
                force_space_names = true;
                false
            }
            change = async {
                if notify_open {
                    notify_changes.recv().await
                } else {
                    std::future::pending().await
                }
            } => {
                // Missed news means something changed: look again all the same.
                if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    notify_open = false;
                }
                false
            }
            () = rt::until(deadline) => false,
        };
        if burst {
            // Changes come in bursts (a sync brings several); one look afterwards is enough.
            rt::sleep(Duration::from_millis(300)).await;
            while let Some(Some(_)) =
                crate::wakers::next_now(std::pin::Pin::new(&mut changes)).await
            {}
        }
    }
}

#[cfg(test)]
mod tests;
