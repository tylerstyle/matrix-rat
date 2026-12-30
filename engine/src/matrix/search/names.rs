//! The names of rooms and people beside a line that was found, safe to draw. Two people with the
//! same name in a room are told apart.

use std::collections::HashMap;

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, UserId};

#[cfg(any(not(target_family = "wasm"), test))]
pub(super) async fn cached_room_name(
    room: &Room,
    cache: &mut HashMap<OwnedRoomId, String>,
) -> String {
    let id = room.room_id().to_owned();
    if let Some(name) = cache.get(&id) {
        return name.clone();
    }
    let clean = crate::text::sanitize_line(&crate::matrix::names::room_name(room).await);
    cache.insert(id, clean.clone());
    clean
}

pub(in crate::matrix) async fn cached_sender_name(
    room: &Room,
    user_id: &UserId,
    cache: &mut HashMap<(OwnedRoomId, OwnedUserId), String>,
) -> String {
    let key = (room.room_id().to_owned(), user_id.to_owned());
    if let Some(name) = cache.get(&key) {
        return name.clone();
    }
    let member_name = member_name(room, user_id).await;
    cache.insert(key, member_name.clone());
    member_name
}

/// The name of `user_id` in `room` as the member list has it, made safe: their display
/// name, or the first part of their ID; with the ID after it where someone else in
/// the room goes by the same name.
pub(in crate::matrix) async fn member_name(room: &Room, user_id: &UserId) -> String {
    let member = room.get_member_no_sync(user_id).await.ok().flatten();
    let name = member
        .as_ref()
        .map(|member| crate::text::sanitize_line(member.name()))
        .filter(|name| !crate::text::is_blank(name))
        .unwrap_or_else(|| crate::text::sanitize_line(user_id.localpart()));
    if member.is_some_and(|member| member.name_ambiguous()) {
        crate::model::disambiguated(&name, user_id.as_str())
    } else {
        name
    }
}
