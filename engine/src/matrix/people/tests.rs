mod on_a_server;

use std::collections::BTreeMap;

use matrix_sdk::Client;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::serde::Raw;
use serde_json::json;

use super::own_names::OwnRoomNames;
use super::shared_checks::{MemberSyncCooldown, MembershipCheck, SharedRoomChecks};
use super::user_info::fetch_user_profile;
use super::{
    Membership, OwnProfile, UserProfile, UserSharedRoom, UserVerifyStatus, clean_name,
    fallback_localpart,
};
use crate::identity::IdentityKey;
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::RoomMember;
use crate::matrix::spaces::fake::{self, Reply};

pub(super) const ROOM: &str = "!room:localhost";

pub(super) fn error(status: u16, code: &str, text: &str) -> Reply {
    let body = json!({ "errcode": code, "error": text });
    Reply::Status(status, body.to_string())
}

/// Whether `request` asks for somebody's membership in [`ROOM`].
pub(super) fn asks_for_a_member(request: &fake::Request) -> bool {
    request.method == "GET"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/state/m.room.member/"))
}

/// A server with [`ROOM`], which says `answer` to every question for a member of it.
pub(super) async fn saying_of_members(answer: Reply) -> fake::Server {
    fake::Server::answering(
        json!({ "join": { ROOM: fake::joined(false, Vec::new()) } }),
        Box::new(move |request| asks_for_a_member(request).then(|| answer.clone())),
    )
    .await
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
        room_names: BTreeMap::from([("!r1:example.org".to_owned(), Some(secret_name.to_owned()))]),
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

/// A member event of `user`, joined under `name` (none: no name).
pub(super) fn member(user: &str, event_id: &str, name: Option<&str>) -> serde_json::Value {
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

pub(super) fn in_timeline(event: &serde_json::Value) -> TimelineEvent {
    TimelineEvent::from_plaintext(Raw::from_json_string(event.to_string()).expect("raw event"))
}

/// What the details say of `user` in `room`.
pub(in crate::matrix) async fn profile_in(client: &Client, user: &str, room: &str) -> UserProfile {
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
