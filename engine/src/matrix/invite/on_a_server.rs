//! Inviting with past messages, end to end against a local homeserver that registers with a
//! token.
//!
//! Start one with `scripts/dev-homeserver.sh`; then
//! `cargo test matrix::invite -- --ignored --test-threads=1`. Each test makes accounts of its
//! own.

use std::pin::Pin;
use std::time::Duration;

use futures::{Stream, StreamExt as _};
use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::history_visibility::{
    HistoryVisibility, RoomHistoryVisibilityEventContent,
};
use matrix_sdk::ruma::events::{EmptyStateKey, InitialStateEvent};
use matrix_sdk::ruma::{OwnedRoomId, RoomId, UserId};
use matrix_sdk::{Client, Room, RoomState};
use matrix_sdk_ui::timeline::{RoomExt as _, Timeline};
use tokio::task::JoinHandle;

use super::tests::{invite, say};
use super::{Asked, Doubt, InviteFailed, PastMessages, PastShared, doubt, join, past_messages};
use crate::matrix::direct::Door;
use crate::matrix::identity::tests::new_identity;
use crate::matrix::invited;
use crate::matrix::manage::{Change, ManageCmd, ManageEvent, RoomJoinRule};
use crate::matrix::own_lists::DirectChats;
use crate::matrix::verify::tests::{first_device, new_account, plain_login, wait_for};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle};

const BUDGET: Duration = Duration::from_secs(20);
const OLD: &str = "the old message";

/// An encrypted room of `owner`'s with an open history, and [`OLD`] in it.
async fn room_with_a_past(owner: &Client) -> Room {
    let mut create = CreateRoom::new();
    create.initial_state = vec![
        InitialStateEvent::new(
            EmptyStateKey,
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
        InitialStateEvent::new(
            EmptyStateKey,
            RoomHistoryVisibilityEventContent::new(HistoryVisibility::Shared),
        )
        .to_raw_any(),
    ];
    let room = owner.create_room(create).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while past_messages(&room, &Door::default()).await != PastMessages::Shareable {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the room's history cannot be shared");
    say(&room, OLD).await;
    room
}

/// What `client` sees of the room. One timeline, kept open, as in the app: it takes in a page
/// of older messages only after `paginate_backwards` has returned, and a new one starts over.
async fn opened(client: &Client, room_id: &RoomId) -> Timeline {
    let room = client.get_room(room_id).unwrap();
    let door = Door::default();
    let opened = door.open_timeline(|| room.timeline_builder()).await;
    opened.unwrap()
}

/// The messages that can be read in it now.
async fn readable(timeline: &Timeline) -> Vec<String> {
    let items = timeline.items().await;
    items
        .iter()
        .filter_map(|item| Some(item.as_event()?.content().as_message()?.body().to_owned()))
        .collect()
}

/// How many messages in it stay locked.
async fn locked(timeline: &Timeline) -> usize {
    let items = timeline.items().await;
    items
        .iter()
        .filter_map(|item| item.as_event())
        .filter(|event| event.content().is_unable_to_decrypt())
        .count()
}

/// Goes back to the start of the room, until `there` is so.
async fn shows(timeline: &Timeline, there: impl AsyncFn() -> bool) -> bool {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !there().await {
            let _ = timeline.paginate_backwards(50).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok()
}

/// Waits until `wanted` can be read in it.
async fn reads(timeline: &Timeline, wanted: &str) -> bool {
    shows(timeline, async || {
        readable(timeline).await.iter().any(|text| text == wanted)
    })
    .await
}

/// Accepts the invitation to the room once it says who it is from.
///
/// The SDK has the room among the invitations a moment before it has saved what is in the one to this
/// room. Whoever accepts it in between never gets the keys to past messages: they are taken from
/// whoever invited, and that is looked up only then. (In the app somebody has to read it first.)
async fn accept(client: &Client, room_id: &RoomId) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(room) = client.get_room(room_id)
                && room.state() == RoomState::Invited
                && invited::read_one(&room).await.is_some()
            {
                let joined = join(&room, &DirectChats::default()).await;
                assert!(matches!(joined, Ok(Ok(()))));
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("no invitation came");
}

/// Somebody with a client of their own, in which their identity was made, syncing.
struct Person {
    client: Client,
    id: String,
    password: String,
    sync: JoinHandle<()>,
    /// Tells of each time that keys to past messages arrive.
    keys: Pin<Box<dyn Stream<Item = ()> + Send>>,
}

impl Person {
    async fn new(prefix: &str) -> Self {
        let (name, password) = new_account(prefix).await;
        let (client, sync) = plain_login(&name, &password).await;
        let keys = client.encryption().historic_room_key_stream().await;
        Self {
            id: client.user_id().unwrap().to_string(),
            password,
            sync,
            keys: Box::pin(keys.unwrap().map(|_| ())),
            client,
        }
    }

    async fn resets(&self) {
        new_identity(&self.client, &self.password).await;
    }

    /// Whether they are sent keys to past messages, or have been since this was asked last.
    async fn is_sent_keys(&mut self) -> bool {
        let next = tokio::time::timeout(Duration::from_secs(3), self.keys.next());
        matches!(next.await, Ok(Some(())))
    }

    /// Nothing of the past came, and no invitation to `room_id`.
    async fn got_nothing(&mut self, room_id: &RoomId) -> bool {
        !self.is_sent_keys().await
            && self
                .client
                .get_room(room_id)
                .is_none_or(|room| room.state() == RoomState::Knocked)
    }

    /// Accepts the invitation and reads what was written before it.
    async fn reads_the_past(&self, room_id: &RoomId) -> bool {
        accept(&self.client, room_id).await;
        let timeline = opened(&self.client, room_id).await;
        if reads(&timeline, OLD).await {
            return true;
        }
        let waits = self
            .client
            .get_pending_key_bundle_details_for_room(room_id)
            .await;
        eprintln!(
            "the past stays shut: {} locked, {} readable, {} items; the keys are {}",
            locked(&timeline).await,
            readable(&timeline).await.len(),
            timeline.items().await.len(),
            match waits {
                Ok(Some(_)) => "still waited for",
                Ok(None) => "taken in, or not wanted",
                Err(_) => "not known of",
            },
        );
        false
    }

    async fn leaves(self) {
        self.sync.abort();
        for room in self.client.joined_rooms() {
            let _ = room.leave().await;
        }
        let _ = self.client.matrix_auth().logout().await;
    }
}

/// Ann writes in an encrypted room with an open history and invites Bob with past messages and
/// Carol without. Bob reads the old message without a restart, Carol does not, and both read
/// the next one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn bob_invited_with_past_messages_reads_them_and_carol_invited_without_does_not() {
    let ann = Person::new("past_a_").await;
    let bob = Person::new("past_b_").await;
    let carol = Person::new("past_c_").await;
    let room = room_with_a_past(&ann.client).await;
    let room_id = room.room_id();
    for (person, share, given) in [
        (&bob, true, PastShared::Given),
        (&carol, false, PastShared::No),
    ] {
        let result = invite(
            &ann.client,
            room_id.as_str(),
            &person.id,
            Asked::Invite,
            share,
            None,
            BUDGET,
        )
        .await;
        assert_eq!(result, Ok(given));
    }
    assert!(bob.reads_the_past(room_id).await);
    accept(&carol.client, room_id).await;

    say(&room, "the next message").await;
    let (his, hers) = (
        opened(&bob.client, room_id).await,
        opened(&carol.client, room_id).await,
    );
    assert!(reads(&his, "the next message").await);
    assert!(reads(&hers, "the next message").await);
    // By now she has all she will get, and the old message is there for her to see.
    assert!(shows(&hers, async || locked(&hers).await > 0).await);
    let hers = readable(&hers).await;
    assert!(!hers.iter().any(|text| text == OLD), "{hers:?}");
    for person in [ann, bob, carol] {
        person.leaves().await;
    }
}

/// Alice with the app's worker and its stores, who has met Bob, in a room of hers with a past.
struct Alice {
    handle: MatrixHandle,
    events: MatrixEventRx,
    root: std::path::PathBuf,
    room_id: OwnedRoomId,
    requests: u64,
}

impl Alice {
    async fn who_met(bob: &Person) -> Self {
        let (name, password) = new_account("ratpasta").await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (handle, mut events) = first_device(&root, &name, &password).await;
        handle.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 1,
            name: "The past".into(),
            topic: None,
            alias: None,
            encrypted: true,
        }));
        let mut made = None;
        wait_for(&mut events, "the room", |event| {
            if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) = event {
                made = Some(result.clone().unwrap());
            }
            made.is_some()
        })
        .await;
        let mut alice = Self {
            handle,
            events,
            root,
            room_id: RoomId::parse(made.unwrap()).unwrap(),
            requests: 1,
        };
        alice.writes_the_old_message().await;
        alice.meets(bob).await;
        alice
    }

    fn manage(&mut self, command: impl FnOnce(u64, String) -> ManageCmd) -> u64 {
        self.requests += 1;
        let command = command(self.requests, self.room_id.to_string());
        self.handle.send(MatrixCmd::Manage(command));
        self.requests
    }

    async fn writes_the_old_message(&mut self) {
        // Its state comes with the sync.
        for _ in 0..100 {
            let asked =
                self.manage(|request, room_id| ManageCmd::PastMessages { request, room_id });
            let mut now = None;
            wait_for(&mut self.events, "what the room shows", |event| {
                if let MatrixEvent::Manage(ManageEvent::PastMessages { request, past }) = event
                    && *request == asked
                {
                    now = Some(*past);
                }
                now.is_some()
            })
            .await;
            if now == Some(PastMessages::Shareable) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let room_id = self.room_id.to_string();
        self.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        self.handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::Outgoing::Text {
                plain: OLD.into(),
                html: None,
                mentions: Default::default(),
            },
            reply_to: None,
        });
        wait_for(&mut self.events, "the old message sent", |event| {
            matches!(event, MatrixEvent::Timeline { room_id: about, messages, .. }
                if *about == room_id && messages.iter().any(|m| m.body == OLD
                    && matches!(m.item, Some(crate::model::ItemRef::Event(_)))))
        })
        .await;
    }

    /// Looks at Bob's details: the identity he has then is taken as his.
    async fn meets(&mut self, bob: &Person) {
        self.handle.send(MatrixCmd::FetchUserProfile {
            request: 1,
            user_id: bob.id.clone(),
            room_id: None,
        });
        wait_for(&mut self.events, "Bob's details", |event| {
            matches!(event, MatrixEvent::UserProfile { result: Ok(_), .. })
        })
        .await;
        assert_eq!(self.doubts(bob).await, None);
    }

    /// What the popup is told about Bob when he is typed in.
    async fn doubts(&mut self, bob: &Person) -> Option<Doubt> {
        let user_id = bob.id.clone();
        let asked = self.manage(|request, room_id| ManageCmd::CheckPerson {
            request,
            room_id,
            user_id,
        });
        let mut told = None;
        wait_for(&mut self.events, "word about Bob", |event| {
            if let MatrixEvent::Manage(ManageEvent::PersonChecked { request, doubt }) = event
                && *request == asked
            {
                told = Some(doubt.clone());
            }
            told.is_some()
        })
        .await;
        told.unwrap()
    }

    async fn invites(
        &mut self,
        bob: &Person,
        despite: Option<Doubt>,
    ) -> Result<PastShared, InviteFailed> {
        let user_id = bob.id.clone();
        let asked = self.manage(|request, room_id| ManageCmd::Invite {
            request,
            room_id,
            user_id,
            share: true,
            despite,
        });
        self.answer(asked).await
    }

    async fn accepts_the_request_of(&mut self, bob: &Person) -> Result<PastShared, InviteFailed> {
        let user_id = bob.id.clone();
        let asked = self.manage(|request, room_id| ManageCmd::AcceptKnock {
            request,
            room_id,
            user_id,
            share: true,
            despite: None,
        });
        self.answer(asked).await
    }

    async fn answer(&mut self, to: u64) -> Result<PastShared, InviteFailed> {
        let mut answer = None;
        wait_for(&mut self.events, "word of the invitation", |event| {
            if let MatrixEvent::Manage(ManageEvent::Invited {
                request, result, ..
            }) = event
                && *request == to
            {
                answer = Some(result.clone());
            }
            answer.is_some()
        })
        .await;
        answer.unwrap()
    }

    /// Bob asks to join, and she sees it.
    async fn is_asked_by(&mut self, bob: &Person) {
        self.manage(|_, room_id| ManageCmd::SetJoinRule {
            room_id,
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        });
        wait_for(&mut self.events, "the new join rule", |event| {
            matches!(event, MatrixEvent::Manage(ManageEvent::Done { change: Change::JoinRule, result, .. })
                if result.is_ok())
        })
        .await;
        let room_id = self.room_id.clone().into();
        bob.client.knock(room_id, None, Vec::new()).await.unwrap();
        self.manage(|_, room_id| ManageCmd::Info { room_id });
        wait_for(&mut self.events, "Bob's request", |event| {
            matches!(event, MatrixEvent::Manage(ManageEvent::Info { result: Ok(details), .. })
                if details.knock_requests.iter().any(|asking| asking.user_id == bob.id))
        })
        .await;
    }

    async fn leaves(mut self) {
        self.manage(|_, _| ManageCmd::StopInfo);
        self.manage(|_, room_id| ManageCmd::Leave { room_id });
        wait_for(&mut self.events, "the room left", |event| {
            matches!(event, MatrixEvent::Manage(ManageEvent::Left { .. }))
        })
        .await;
        self.handle.send(MatrixCmd::Logout);
        wait_for(&mut self.events, "the logout", |event| {
            matches!(event, MatrixEvent::LoggedOut)
        })
        .await;
        self.handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while self.events.recv().await.is_some() {}
        })
        .await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Alice is told that Bob has another identity, nothing goes to him, and once she says to
/// share all the same, he reads what was written before.
async fn bob_reset_his_identity(asks_to_join: bool) {
    let mut bob = Person::new("ratpastb").await;
    let mut alice = Alice::who_met(&bob).await;
    if asks_to_join {
        alice.is_asked_by(&bob).await;
    }
    bob.resets().await;
    let failed = if asks_to_join {
        alice.accepts_the_request_of(&bob).await
    } else {
        // Whether or not the popup has heard of it yet.
        alice.invites(&bob, None).await
    }
    .unwrap_err();
    assert!(matches!(failed.doubt, Some(Doubt::Changed(_))));
    let not_yet = if asks_to_join {
        format!("{} is not let in yet.", bob.id)
    } else {
        "Not invited yet.".to_owned()
    };
    assert_eq!(
        failed.text,
        format!(
            "Identity changed: ask them. Most people reset it themselves. Make sure before you \
             share past messages. {not_yet}"
        )
    );
    assert_eq!(alice.doubts(&bob).await, failed.doubt);
    assert!(bob.got_nothing(&alice.room_id).await);

    assert_eq!(
        alice.invites(&bob, failed.doubt).await,
        Ok(PastShared::Given)
    );
    assert!(bob.is_sent_keys().await);
    assert!(bob.reads_the_past(&alice.room_id).await);
    bob.leaves().await;
    alice.leaves().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn bob_with_a_new_identity_reads_the_past_once_alice_was_told_and_said_so() {
    bob_reset_his_identity(false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn bob_who_asks_to_join_with_a_new_identity_is_let_in_once_alice_was_told_and_said_so() {
    bob_reset_his_identity(true).await;
}

/// `ann` compares keys with `bob`, or says that she did, and the server knows.
async fn verify(ann: &Person, bob: &Person) {
    let id = UserId::parse(&bob.id).unwrap();
    let identity = crate::matrix::direct::identity_now(&ann.client, &id)
        .await
        .unwrap();
    identity.unwrap().verify().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let identity = crate::matrix::direct::identity_now(&ann.client, &id)
                .await
                .unwrap();
            if identity.unwrap().is_verified() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the verification does not show");
}

/// `ann` had verified `bob`, which counts no longer: whatever she says, he is sent nothing.
async fn is_refused(ann: &Person, room: &Room, bob: &mut Person) {
    assert_eq!(
        doubt(room, &Door::default(), &bob.id).await,
        Some(Doubt::NoLongerVerified)
    );
    for (despite, text) in [
        (
            None,
            "No longer verified. Their identity or yours changed: verify them again, or withdraw \
             the verification in their User info, to share past messages. Not invited yet.",
        ),
        (
            Some(&Doubt::NoLongerVerified),
            "Not invited. Past messages could not be shared: their identity or yours changed \
             since you verified them. Verify them again or withdraw the verification in their User \
             info, or turn sharing off.",
        ),
    ] {
        let failed = invite_with_the_past(ann, room, bob, despite).await;
        assert_eq!(failed.unwrap_err().text, text);
    }
    assert!(bob.got_nothing(room.room_id()).await);
}

async fn invite_with_the_past(
    ann: &Person,
    room: &Room,
    bob: &Person,
    despite: Option<&Doubt>,
) -> Result<PastShared, InviteFailed> {
    let room_id = room.room_id().as_str();
    invite(
        &ann.client,
        room_id,
        &bob.id,
        Asked::Invite,
        true,
        despite,
        BUDGET,
    )
    .await
}

/// Without a word more, the invitation goes out and he reads the past.
async fn goes_through(ann: &Person, room: &Room, bob: &Person) {
    assert_eq!(doubt(room, &Door::default(), &bob.id).await, None);
    assert_eq!(
        invite_with_the_past(ann, room, bob, None).await,
        Ok(PastShared::Given)
    );
    assert!(bob.reads_the_past(room.room_id()).await);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn bob_who_was_verified_and_reset_his_identity_reads_the_past_by_either_way_out() {
    let ann = Person::new("ratpastv").await;
    let mut bob = Person::new("ratpastw").await;
    let first = room_with_a_past(&ann.client).await;
    let second = room_with_a_past(&ann.client).await;
    verify(&ann, &bob).await;
    assert_eq!(doubt(&first, &Door::default(), &bob.id).await, None);

    bob.resets().await;
    is_refused(&ann, &first, &mut bob).await;
    verify(&ann, &bob).await;
    goes_through(&ann, &first, &bob).await;
    assert!(bob.is_sent_keys().await);

    bob.resets().await;
    is_refused(&ann, &second, &mut bob).await;
    let id = UserId::parse(&bob.id).unwrap();
    let identity = ann.client.encryption().get_user_identity(&id).await;
    let identity = identity.unwrap().unwrap();
    identity.withdraw_verification().await.unwrap();
    goes_through(&ann, &second, &bob).await;
    for person in [ann, bob] {
        person.leaves().await;
    }
}

/// Bob is who he was, but her new identity has not vouched for him.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn after_a_reset_of_her_own_identity_ann_verifies_bob_anew_before_he_reads_the_past() {
    let ann = Person::new("ratpasto").await;
    let mut bob = Person::new("ratpastp").await;
    let room = room_with_a_past(&ann.client).await;
    verify(&ann, &bob).await;
    assert_eq!(doubt(&room, &Door::default(), &bob.id).await, None);

    ann.resets().await;
    assert_eq!(
        past_messages(&room, &Door::default()).await,
        PastMessages::Shareable
    );
    is_refused(&ann, &room, &mut bob).await;
    verify(&ann, &bob).await;
    goes_through(&ann, &room, &bob).await;
    for person in [ann, bob] {
        person.leaves().await;
    }
}
