//! The member events of every sync. [`follow_members`] reads each response as a whole and passes on
//! what follows from it: the user's own name in a room, rooms whose details are to be looked at
//! again, and remembered answers about shared rooms that may not be true any more.

use std::sync::Arc;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::room::member::{MembershipState, SyncRoomMemberEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk::sync::{RoomUpdates, State as SyncState};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, broadcast, watch};

use super::clean_name;
use super::own_names::{OwnInRoom, OwnMember, OwnRoomNames};
use super::shared_checks::SharedRoomChecks;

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
pub(super) fn note_members(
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
pub(in crate::matrix) async fn follow_members(
    mut updates: broadcast::Receiver<RoomUpdates>,
    own: Option<OwnedUserId>,
    own_room_names: OwnRoomNames,
    shared_checks: SharedRoomChecks,
    refresh: Arc<crate::matrix::manage::Refresh>,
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
                    crate::matrix::manage::bump_refresh(&refresh, room_id);
                },
            ),
            // Responses were missed, and with them perhaps a member event of the user's:
            // what was noted may be out of date. The readers fall back on the SDK's store,
            // and everything that shows the user looks again.
            Err(RecvError::Lagged(_)) => {
                own_room_names.clear();
                shared_checks.clear();
                crate::matrix::manage::bump_watched(&refresh);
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

#[cfg(test)]
mod tests;
