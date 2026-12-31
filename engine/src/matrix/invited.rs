//! Who invited the user to a room, and whether to a chat between two.
//!
//! The room list needs both for every invitation, whenever it is made: one from somebody who is
//! ignored is left out, and one to a chat between two is drawn as such. Only the store has them,
//! in the invitation itself, and the session's loop waits for it. So each invitation is looked at
//! once for both, and several at a time: one after the other, ten of them took a phone's page
//! longer than everything else in the list.

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::deserialized_responses::MemberEvent;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId};
use matrix_sdk::{Room, RoomState};

use crate::rt;

/// So many invitations are read at a time.
const AT_ONCE: usize = 16;

/// So long somebody who accepts an invitation waits for it to be readable (see [`readable`]).
pub(super) const PATIENCE: Duration = Duration::from_secs(2);

/// What an invitation says.
pub(super) struct Invited {
    pub by: OwnedUserId,
    /// To a chat between two.
    pub direct: bool,
}

/// What the invitations among `rooms` say. One that the store cannot tell of is missing.
pub(super) async fn read(rooms: impl Iterator<Item = &Room>) -> HashMap<OwnedRoomId, Invited> {
    let rooms = rooms.filter(|room| room.state() == RoomState::Invited);
    let reads = rooms.cloned().map(|room| async move {
        let invited = read_one(&room).await?;
        Some((room.room_id().to_owned(), invited))
    });
    let reads: Vec<_> = reads.collect();
    futures::stream::iter(reads)
        .buffer_unordered(AT_ONCE)
        .filter_map(std::future::ready)
        .collect()
        .await
}

/// What the invitation to `room` says, if the store can tell.
pub(super) async fn read_one(room: &Room) -> Option<Invited> {
    let us = room.get_member_no_sync(room.own_user_id()).await.ok()??;
    let direct = match us.event().as_ref() {
        MemberEvent::Stripped(event) => event.content.is_direct.unwrap_or(false),
        MemberEvent::Sync(_) => false,
    };
    let by = us.event().sender().to_owned();
    Some(Invited { by, direct })
}

/// Waits until the invitation to `room` can be read, but no longer than `at_most`. There is nothing to
/// wait for in a room we are not invited to.
///
/// The SDK has a room among the invitations a moment before it has saved what is in the one to this
/// room. To join in between is to join as if nobody had invited: the keys to past messages are taken
/// only from whoever did, and that is looked up once, before the join.
pub(super) async fn readable(room: &Room, at_most: Duration) {
    let read = async {
        while room.state() == RoomState::Invited && read_one(room).await.is_none() {
            rt::sleep(Duration::from_millis(20)).await;
        }
    };
    if rt::timeout(at_most, read).await.is_err() {
        tracing::warn!("an invitation could not be read before it was accepted");
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::collections::HashSet;

    use matrix_sdk::ruma::{owned_user_id, room_id};
    use matrix_sdk_ui::room_list_service::RoomListItem;
    use serde_json::{Value, json};

    use super::*;
    use crate::matrix::room_list::summarize;
    use crate::matrix::room_list_previews::Previews;
    use crate::matrix::spaces::fake;
    use crate::matrix::{left, names, notify, safety};

    /// An invitation, to a chat between two if it is `direct`.
    fn invitation(direct: Option<bool>) -> Value {
        let mut invited = fake::invited(false);
        let events = invited["invite_state"]["events"].as_array_mut().unwrap();
        for event in events {
            if let Some(direct) = direct.filter(|_| event["type"] == "m.room.member") {
                event["content"]["is_direct"] = json!(direct);
            }
        }
        invited
    }

    /// Each invitation says who it is from and whether to a chat between two, as the SDK says it
    /// for one room; and the other rooms are not among them.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_invitation_says_who_it_is_from_and_whether_it_is_to_a_chat_between_two() {
        let server = fake::Server::start(json!({
            "join": { "!mine:localhost": fake::joined(false, vec![]) },
            "invite": {
                "!chat:localhost": invitation(Some(true)),
                "!group:localhost": invitation(Some(false)),
                "!silent:localhost": invitation(None),
            },
            "knock": { "!asked:localhost": fake::knocked(false) },
        }))
        .await;
        let client = fake::client(&server).await;
        let rooms = client.rooms();
        assert_eq!(rooms.len(), 5);

        let invited = read(rooms.iter()).await;
        assert_eq!(invited.len(), 3);
        for (room, direct) in [
            (room_id!("!chat:localhost"), true),
            (room_id!("!group:localhost"), false),
            (room_id!("!silent:localhost"), false),
        ] {
            let sdk = client.get_room(room).unwrap();
            let read = &invited[room];
            assert_eq!(read.direct, direct, "{room}");
            assert_eq!(read.direct, sdk.is_direct().await.unwrap(), "{room}");
            let details = sdk.invite_details().await.unwrap();
            assert_eq!(read.by, details.inviter_id, "{room}");
        }
    }

    /// The list has no invitation from somebody who is ignored, and says of the others which are to a
    /// chat between two.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_list_has_no_invitation_from_somebody_who_is_ignored() {
        let server = fake::Server::start(json!({ "invite": {
            "!chat:localhost": invitation(Some(true)),
            "!group:localhost": invitation(Some(false)),
        } }))
        .await;
        let client = fake::client(&server).await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let settings = client.notification_settings().await;
        let (ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let listed = async || {
            let mut listed = summarize(
                &rooms,
                &Previews::default(),
                &names::Names::default(),
                &ignored,
                &left::LeftRooms::default(),
                &settings,
                &notify::OwnMembers::default(),
            )
            .await;
            listed.sort_by(|a, b| a.id.cmp(&b.id));
            let listed = listed.into_iter();
            listed
                .map(|room| (room.id, room.direct))
                .collect::<Vec<_>>()
        };
        let both = [("!chat:localhost", true), ("!group:localhost", false)];
        assert_eq!(
            listed().await,
            both.map(|(id, direct)| (id.to_owned(), direct))
        );
        ignore.send_replace(
            [owned_user_id!("@carol:localhost")]
                .into_iter()
                .collect::<HashSet<_>>()
                .into(),
        );
        assert_eq!(listed().await.len(), 2, "somebody else is ignored");
        ignore.send_replace(
            [owned_user_id!("@bob:localhost")]
                .into_iter()
                .collect::<HashSet<_>>()
                .into(),
        );
        assert_eq!(listed().await, []);
    }

    /// More invitations than are read at a time are all read.
    #[tokio::test(flavor = "multi_thread")]
    async fn very_many_invitations_are_all_read() {
        let many = 3 * AT_ONCE + 1;
        let invites = (0..many).map(|n| (format!("!room{n}:localhost"), invitation(Some(true))));
        let invites: serde_json::Map<_, _> = invites.collect();
        let server = fake::Server::start(json!({ "invite": invites })).await;
        let client = fake::client(&server).await;
        let invited = read(client.rooms().iter()).await;
        assert_eq!(invited.len(), many);
        assert!(invited.values().all(|invited| invited.direct));
    }
}
