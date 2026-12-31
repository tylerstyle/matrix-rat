//! A room that is encrypted only after somebody came and somebody else went.

use matrix_sdk::ruma::api::client::state::send_state_event::v3::Request as SendState;

use super::*;
use crate::matrix::{Change, ManageCmd, ManageEvent};

/// Where the user turns encryption on.
#[derive(Clone, Copy, PartialEq)]
enum Encrypts {
    Here,
    Elsewhere,
    /// Elsewhere, and the app is started only after that.
    WhileClosed,
}

impl Stage {
    /// A room that is not encrypted, with ann and `other` in it when ann's app hears of it.
    async fn clear_room_with(&mut self, name: &str, other: &Client) -> OwnedRoomId {
        self.stop().await;
        let mut create = CreateRoom::new();
        create.name = Some(name.to_owned());
        let room = self.elsewhere.create_room(create).await.expect("a room");
        let id = room.room_id().to_owned();
        self.invite(&id, other).await;
        other.join_room_by_id(&id).await.expect("somebody joins");
        self.start();
        self.caught_up().await;
        id
    }

    async fn invite(&self, room: &RoomId, who: &Client) {
        let who = who.user_id().unwrap().to_owned();
        let recipient = InvitationRecipient::UserId(InviteUserId::new(who));
        self.elsewhere
            .send(InviteRequest::new(room.to_owned(), recipient))
            .await
            .expect("the invitation");
    }

    /// Turns encryption on, until the app knows.
    async fn encrypts(&mut self, room: &RoomId, how: Encrypts) {
        if how != Encrypts::Here {
            if how == Encrypts::WhileClosed {
                self.stop().await;
            }
            let content = RoomEncryptionEventContent::with_recommended_defaults();
            let request = SendState::new(room.to_owned(), &Default::default(), &content).unwrap();
            self.elsewhere.send(request).await.expect("encrypted");
            if how == Encrypts::WhileClosed {
                self.start();
                self.caught_up().await;
            } else {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            return;
        }
        self.ann
            .send(MatrixCmd::Manage(ManageCmd::EnableEncryption {
                room_id: room.to_string(),
            }));
        wait_for(&mut self.events, "encryption", |e| match e {
            MatrixEvent::Manage(ManageEvent::Done {
                change: Change::EnableEncryption,
                result,
                ..
            }) => {
                assert!(result.is_ok(), "not encrypted: {result:?}");
                true
            }
            _ => false,
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn who_came_before_a_room_was_encrypted_has_the_keys_and_who_went_has_not() {
    let mut stage = Stage::new("encrypted-later").await;
    let (carol_name, carol_password) = new_account("latecarol").await;
    let (carol, _) = plain_login(&carol_name, &carol_password).await;
    // The rooms carol was given a key of.
    let given = Arc::new(Mutex::new(HashSet::new()));
    let received = carol.encryption().room_keys_received_stream().await;
    let received = received.expect("carol has keys");
    tokio::spawn({
        let given = given.clone();
        async move {
            use futures::StreamExt;
            let mut received = std::pin::pin!(received);
            while let Some(infos) = received.next().await {
                let rooms = infos.into_iter().flatten().map(|info| info.room_id);
                given.lock().unwrap().extend(rooms);
            }
        }
    });
    let mut could = Vec::new();
    for (name, went, speaks, how) in [
        ("only came", false, false, Encrypts::Here),
        ("came and went", true, false, Encrypts::Here),
        ("came and went, elsewhere", true, false, Encrypts::Elsewhere),
        ("came and went, closed", true, false, Encrypts::WhileClosed),
        ("came and went, spoke", true, true, Encrypts::Here),
    ] {
        let room = stage.clear_room_with(name, &carol).await;
        stage.open(&room).await;
        let there = stage.bob_joins(&room).await;
        if went {
            carol
                .get_room(&room)
                .expect("carol's room")
                .leave()
                .await
                .expect("carol leaves");
        }
        if speaks {
            stage.bob_writes(&there, "bob is here", true).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        stage.encrypts(&room, how).await;
        let text = format!("hello, {name}");
        stage.write(&room, &text).await;
        let bob_read = stage.bob_reads(&text).await;
        // Carol's key would come with the message, at the latest a moment after bob's.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let carol_has_key = given.lock().unwrap().contains(&room);
        println!("{name}: bob could read: {bob_read}; carol has the key: {carol_has_key}");
        could.push((name, bob_read, carol_has_key));
    }
    let _ = carol.matrix_auth().logout().await;
    stage.end().await;
    // (Carol stays in the first room, which also shows that her keys are seen here.)
    let right = |(name, bob_read, carol_has_key): &(&str, bool, bool)| {
        *bob_read && *carol_has_key == (*name == "only came")
    };
    assert!(could.iter().all(right), "{could:?}");
}
