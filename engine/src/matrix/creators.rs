//! Who made a room, and by which rules: without that its levels say nothing.
//!
//! From version 12 of rooms on, whoever made one is above all its levels, and is not even among
//! them (`m.room.power_levels`). So a level means something only to who knows the version of the
//! room and who made it. Both are in its first event (`m.room.create`), which never changes.
//!
//! The store has that event once the sync has told of the room. Right after a room was made or
//! joined, or while the sync hangs, it has neither of the two, though the server already says
//! what the levels are. Then the server is asked for this event as well ([`Made::of`]). If that
//! says nothing either, the levels are not known: whoever made a room of version 12 would look
//! like somebody without any.

use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::create::RoomCreateEventContent;
use matrix_sdk::ruma::events::room::power_levels::{
    RoomPowerLevels, RoomPowerLevelsEventContent, RoomPowerLevelsSource,
};
use matrix_sdk::ruma::room_version_rules::AuthorizationRules;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use serde::Deserialize;

use super::on_server;

/// Who made a room, and the rules of its version.
pub(super) struct Made {
    rules: AuthorizationRules,
    creators: Vec<OwnedUserId>,
}

/// The first event of a room, as the server gives it.
#[derive(Deserialize)]
struct First {
    sender: OwnedUserId,
    content: RoomCreateEventContent,
}

impl Made {
    /// `None` if neither the store has it nor the server says it within `limit`.
    pub(super) async fn of(room: &Room, limit: Duration) -> Option<Self> {
        // (Without the event in the store, these are the rules the SDK takes for a version it
        // does not know.)
        let rules = room.clone_info().room_version_rules_or_default();
        if let Some(creators) = room.creators() {
            let rules = rules.authorization;
            return Some(Self { rules, creators });
        }
        let event = on_server::event(room, StateEventType::RoomCreate, "", limit).await;
        let First { sender, content } = event.ok()?.deserialize_as_unchecked().ok()?;
        let mut creators = vec![sender];
        creators.extend(content.additional_creators);
        Some(Self {
            rules: content.room_version.rules().unwrap_or(rules).authorization,
            creators,
        })
    }

    /// What the levels `content` mean in this room.
    pub(super) fn levels(&self, content: RoomPowerLevelsEventContent) -> RoomPowerLevels {
        let source = RoomPowerLevelsSource::Original(content);
        RoomPowerLevels::new(source, &self.rules, self.creators.iter().cloned())
    }

    /// Whether `user` made the room and is above all its levels for that. They must not be among
    /// them then.
    pub(super) fn above_all(&self, user: &UserId) -> bool {
        self.rules.explicitly_privilege_room_creators
            && self.creators.iter().any(|creator| creator == user)
    }

    #[cfg(test)]
    pub(super) fn for_test(rules: &AuthorizationRules, creators: Vec<OwnedUserId>) -> Self {
        let rules = rules.clone();
        Self { rules, creators }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use matrix_sdk::Client;
    use matrix_sdk::ruma::{Int, user_id};
    use serde_json::{Value, json};

    use crate::matrix::levels::{self, Turns};
    use crate::matrix::manage::{Failed, PermissionsEdit, RoomPermissions};
    use crate::matrix::people::tests::profile_in;
    use crate::matrix::spaces::fake::{self, Reply};

    const ROOM: &str = "!room:localhost";
    const BOB: &str = "@bob:localhost";

    /// [`ROOM`], which we made, in a store without its first event, on a server that gives this
    /// one with `content` when it is asked for it whole, and has bob at the level 50.
    async fn room_with(content: Option<Value>) -> (fake::Server, Client) {
        let mut joined = fake::joined(false, Vec::new());
        joined["state"]["events"].as_array_mut().unwrap().remove(0);
        let server = fake::Server::answering(
            json!({ "join": { ROOM: joined } }),
            Box::new(move |request| {
                let asked = request.path.split("/state/").nth(1)?;
                if request.method == "PUT" {
                    return Some(Reply::Json(json!({ "event_id": "$sent" }).to_string()));
                }
                let answer = match asked.trim_end_matches('/') {
                    "m.room.create" => {
                        let content = content.clone()?;
                        match request.query.contains("format=event") {
                            true => fake::state("m.room.create", "", content),
                            false => content,
                        }
                    }
                    "m.room.power_levels" => json!({ "users": { BOB: 50 }, "invite": 25 }),
                    _ => json!({ "membership": "join" }),
                };
                Some(Reply::Json(answer.to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        assert!(
            client
                .get_room(ROOM.try_into().unwrap())
                .unwrap()
                .creators()
                .is_none()
        );
        (server, client)
    }

    /// What somebody was made a moment ago is shown, though no sync has told of the room since;
    /// and nothing is said of their level where nobody knows who made the room.
    #[tokio::test]
    async fn a_level_is_known_before_the_sync_has_told_who_made_the_room() {
        let made_by_both = json!({ "room_version": "12", "additional_creators": [BOB] });
        for (content, level, known) in [
            (
                Some(json!({ "room_version": "11", "creator": fake::ME })),
                50,
                true,
            ),
            (Some(json!({ "room_version": "12" })), 50, true),
            (Some(made_by_both), i64::MAX, true),
            (Some(json!({ "room_version": 12 })), 0, false),
            (None, 0, false),
        ] {
            let case = format!("{content:?}");
            let (_server, client) = room_with(content).await;
            let profile = profile_in(&client, BOB, ROOM).await;
            let member = profile.room_member.member().expect("a member");
            assert_eq!(member.power_level, level, "{case}");
            assert_eq!(profile.permissions_pending, !known, "{case}");
        }
    }

    /// The same when a level or a permission is changed: we made the room, and in one of version
    /// 12 that is all that lets us.
    #[tokio::test]
    async fn who_made_a_room_changes_its_levels_before_the_sync_has_told_of_it() {
        let made_by_both = json!({ "room_version": "12", "additional_creators": [BOB] });
        for (content, permissions, role) in [
            (Some(json!({ "room_version": "12" })), true, true),
            (Some(made_by_both), true, false),
            (Some(json!({ "room_version": "11" })), false, true),
            (None, false, true),
        ] {
            let case = format!("{content:?}");
            let (server, client) = room_with(content).await;
            let room = client.get_room(ROOM.try_into().unwrap()).unwrap();
            let sent = || server.sent_state(ROOM).len();
            let edit = PermissionsEdit {
                next: RoomPermissions {
                    invite: 50,
                    ..RoomPermissions::default()
                },
                ..PermissionsEdit::default()
            };
            let done = levels::set_permissions(&room, &Turns::default(), &edit).await;
            let done = done.map_err(Failed::could_not);
            assert_eq!(done.is_ok(), permissions, "{case}: {done:?}");
            assert_eq!(sent(), usize::from(permissions), "{case}");

            let bob = user_id!("@bob:localhost");
            let done = levels::set_role(&room, &Turns::default(), bob, Int::from(75)).await;
            let done = done.map_err(Failed::could_not);
            assert_eq!(done.is_ok(), role, "{case}: {done:?}");
            assert_eq!(
                sent(),
                usize::from(permissions) + usize::from(role),
                "{case}"
            );
        }
    }
}
