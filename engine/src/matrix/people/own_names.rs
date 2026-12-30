//! The user's name in each room, which need not be the one of their profile: what the last member
//! event said of it ([`OwnRoomNames`]), and giving oneself another one in one room.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use matrix_sdk::ruma::OwnedMxcUri;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::{Client, Room};

use super::clean_name;
use crate::matrix::manage::{Failed, failed, room as resolve_room};
use crate::matrix::{on_server, requests};
use crate::rt;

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
pub(super) struct OwnInRoom {
    pub(super) name: Option<String>,
    /// Kept only to tell whether a member event changed anything.
    pub(super) avatar: Option<OwnedMxcUri>,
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
    pub(super) fn apply(&self, room_id: &str, member: OwnMember) -> bool {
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
    pub(super) fn clear(&self) {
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
pub(super) enum OwnMember {
    /// In the room (joined, or knocking), with this name and picture.
    In(OwnInRoom),
    /// Gone from it (left, or banned).
    Out,
}

pub(in crate::matrix) async fn set_room_display_name(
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
pub(in crate::matrix) async fn room_own_display_name(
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

#[cfg(test)]
mod tests;
