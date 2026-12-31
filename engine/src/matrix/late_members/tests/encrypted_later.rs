//! The list of members of an encrypted room is given up once since the room is encrypted: before that
//! nobody is given a key there, and who comes and goes is not looked at.

use std::collections::HashSet;
use std::future::Future;
use std::task::Poll;

use matrix_sdk::ruma::events::room::encryption::PossiblyRedactedRoomEncryptionEventContent;
use matrix_sdk_base::store::RoomLoadSettings;

use super::*;
use crate::matrix::late_members::since_encrypted::DONE;
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::tests::{commands, next_manage};
use crate::matrix::manage::{ManageCmd, ManageEvent};

mod on_its_way;

fn encryption() -> Value {
    json!({ "algorithm": "m.megolm.v1.aes-sha2" })
}

/// The room's encryption as the store has it from now on: that there is none, or `content`.
async fn encryption_is(room: &Room, content: Option<Value>) {
    let content = content.map(|content| {
        serde_json::from_value::<PossiblyRedactedRoomEncryptionEventContent>(content).unwrap()
    });
    room.update_room_info(|mut info| {
        info.mark_encryption_state_synced();
        info.set_encryption_event(content);
        (info, RoomInfoNotableUpdateReasons::empty())
    })
    .await;
}

/// Has `late` work in a sync answer with this of the room, as it does in a session.
async fn answered(late: &LateMembers, room: &Room, update: JoinedRoomUpdate) {
    let mut news = RoomUpdates::default();
    news.joined.insert(room.room_id().to_owned(), update);
    late.see_who_is_encrypted(&room.client(), &news).await;
    let update = &news.joined[room.room_id()];
    hear(late, room, update).await;
}

/// The room is encrypted from now on, and a sync answer tells so.
async fn becomes_encrypted(late: &LateMembers, room: &Room) {
    encryption_is(room, Some(encryption())).await;
    let event = [fake::state("m.room.encryption", "", encryption())];
    answered(late, room, answer(&event, &event)).await;
}

/// The rooms that the store has as done.
async fn done(client: &Client) -> HashSet<String> {
    let kept = client.state_store().get_custom_value(DONE).await.unwrap();
    kept.map_or_else(HashSet::new, |kept| serde_json::from_slice(&kept).unwrap())
}

fn only_this() -> HashSet<String> {
    HashSet::from([ROOM.to_owned()])
}

/// Eve is in the first list, and bob in every later one instead of her: the server counts as many
/// people as before.
fn bob_for_eve(n: usize) -> fake::Reply {
    fake::Reply::Json(match n {
        0 => list(&[(fake::ME, "join"), (EVE, "join")]),
        _ => list(&[(fake::ME, "join"), (BOB, "join"), (EVE, "leave")]),
    })
}

async fn bob_came_and_eve_went(room: &Room) {
    let there = (membership(room, BOB).await, membership(room, EVE).await);
    assert_eq!(
        there,
        (Some(MembershipState::Join), Some(MembershipState::Leave))
    );
}

#[tokio::test]
async fn who_came_before_a_room_was_encrypted_is_given_the_keys_and_who_went_is_not() {
    let (server, room, late) = a_clear_room_in_a_session().await;
    let news = [member_event(BOB, "join"), member_event(EVE, "leave")];
    answered(&late, &room, answer(&news, &[])).await;
    assert_eq!(done(&room.client()).await, HashSet::new());

    becomes_encrypted(&late, &room).await;
    assert_eq!(lists_asked_for(&server), 1, "nobody writes there yet");
    about_to_send(&room).await;
    bob_came_and_eve_went(&room).await;
    assert_eq!(done(&room.client()).await, only_this());

    // Once: the list is whole from here on.
    answered(&late, &room, answer(&[], &[])).await;
    late.see_to(&room, 1, false).await;
    about_to_send(&room).await;
    assert_eq!(lists_asked_for(&server), 2);
}

/// Encryption was turned on while the app was closed, or before it kept which rooms are done.
#[tokio::test]
async fn a_room_that_is_encrypted_at_the_start_and_not_done_has_its_list_given_up_once() {
    let (server, room, late) = stage(true, 2, bob_for_eve).await;
    late.begin(&room.client()).await;
    assert!(!room.are_members_synced());
    about_to_send(&room).await;
    bob_came_and_eve_went(&room).await;

    for _ in 0..2 {
        LateMembers::default().begin(&room.client()).await;
        about_to_send(&room).await;
    }
    assert_eq!(lists_asked_for(&server), 2);
}

/// A room that is not encrypted, in a session that has begun.
async fn a_clear_room_in_a_session() -> (fake::Server, Room, LateMembers) {
    let (server, room, late) = stage(false, 2, bob_for_eve).await;
    encryption_is(&room, None).await;
    late.begin(&room.client()).await;
    assert!(room.are_members_synced());
    (server, room, late)
}

async fn until_done(room: &Room) {
    for _ in 0..500 {
        if done(&room.client()).await == only_this() {
            assert!(!room.are_members_synced());
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the room is not done");
}

/// The room is encrypted from now on. Of the answers of the sync, which are followed for a while,
/// `missed` are lost, and then one comes that tells of the room, if none was.
async fn encrypted_while_followed(missed: usize) {
    let (_server, room, late) = a_clear_room_in_a_session().await;
    let (tell, updates) = tokio::sync::broadcast::channel(1);
    let follows = tokio::spawn(late.follow(room.client(), updates));
    tell.send(RoomUpdates::default()).unwrap();
    while !tell.is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    encryption_is(&room, Some(encryption())).await;
    let mut news = RoomUpdates::default();
    if missed == 0 {
        let event = [fake::state("m.room.encryption", "", encryption())];
        let update = answer(&[], &event);
        news.joined.insert(room.room_id().to_owned(), update);
    }
    // (There is room for one, and nobody listens in between.)
    for _ in 0..=missed {
        tell.send(news.clone()).unwrap();
    }
    until_done(&room).await;
    follows.abort();
}

#[tokio::test]
async fn a_room_that_an_answer_tells_to_be_encrypted_has_its_list_given_up() {
    encrypted_while_followed(0).await;
}

#[tokio::test]
async fn a_room_that_a_missed_answer_told_to_be_encrypted_has_its_list_given_up() {
    encrypted_while_followed(2).await;
}

/// The store has the room as encrypted before `late` hears of an answer, or without any: the server
/// was asked.
#[tokio::test]
async fn what_is_sent_before_anybody_told_of_the_encryption_is_for_who_is_there_now() {
    for blind in [false, true] {
        let (server, room, late) = a_clear_room_in_a_session().await;
        encryption_is(&room, Some(encryption())).await;
        let sees_to = door_with(&late);
        let limit = Duration::from_secs(20);
        let seen_to = sees_to.see_to_the_members(&room, 1, blind, limit).await;
        assert!(seen_to.is_ok());
        bob_came_and_eve_went(&room).await;
        assert_eq!(done(&room.client()).await, only_this());
        assert_eq!(lists_asked_for(&server), 2, "blind: {blind}");
    }
}

/// A message is written in the moment in which the store has the room as encrypted, and nobody has
/// looked at that answer yet.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_before_anybody_told_of_the_encryption_is_for_who_is_there_now() {
    let (server, room, late) = a_clear_room_in_a_session().await;
    let (timelines, mut events, _watches) = live_timelines_of(room.client(), &LeftRooms::default());
    let mut timelines = timelines.with_late_members(late);
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    encryption_is(&room, Some(encryption())).await;
    timelines
        .handle(MatrixCmd::Send {
            send: 1,
            room_id: ROOM.to_owned(),
            message: crate::format::parse("hello"),
            reply_to: None,
        })
        .await;
    for _ in 0..1000 {
        if sent_as(&server, "m.room.encrypted") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sent_as(&server, "m.room.encrypted"), 1);
    assert_eq!(lists_asked_for(&server), 2);
    bob_came_and_eve_went(&room).await;
    assert_eq!(done(&room.client()).await, only_this());
}

/// The task that follows the answers ended by a crash and was started again.
#[tokio::test]
async fn a_room_encrypted_while_nobody_followed_the_answers_has_its_list_given_up() {
    let (_server, room, late) = a_clear_room_in_a_session().await;
    encryption_is(&room, Some(encryption())).await;
    let (_tell, updates) = tokio::sync::broadcast::channel(1);
    let follows = tokio::spawn(late.follow(room.client(), updates));
    until_done(&room).await;
    follows.abort();
}

/// Does no more than `most` steps of `work`. Whether it got to its end.
async fn cut_off_after(most: usize, work: impl Future<Output = ()>) -> bool {
    let mut work = std::pin::pin!(work);
    let mut steps = 0;
    std::future::poll_fn(|cx| {
        if steps == most {
            return Poll::Ready(false);
        }
        steps += 1;
        work.as_mut().poll(cx).map(|()| true)
    })
    .await
}

/// An encrypted room in databases, whose list counts as whole there.
struct Kept {
    client: Client,
    folder: std::path::PathBuf,
    server: fake::Server,
}

impl Drop for Kept {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Kept {
    async fn new() -> Self {
        Self::with_lists(bob_for_eve).await
    }

    /// The list of its members is `lists(n)` the `n`th time it is asked for.
    async fn with_lists(lists: impl Fn(usize) -> fake::Reply + Send + Sync + 'static) -> Self {
        let folder = crate::matrix::test_folder("since-encrypted");
        let encrypted = fake::state("m.room.encryption", "", encryption());
        let rooms = json!({ "join": { ROOM: fake::joined(false, vec![encrypted]) } });
        let asked = AtomicUsize::new(0);
        let answer = move |request: &fake::Request| {
            let is_list = request.path.ends_with("/members");
            is_list.then(|| lists(asked.fetch_add(1, Ordering::SeqCst)))
        };
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let kept = Self {
            client: fake::client_with_databases(&server, &folder).await,
            folder,
            server,
        };
        kept.has_it_as_whole().await;
        kept
    }

    fn room(&self) -> Room {
        self.client.get_room(room_id!("!late:localhost")).unwrap()
    }

    async fn has_it_as_whole(&self) {
        let as_whole = |mut info: RoomInfo| {
            info.mark_members_synced();
            (info, RoomInfoNotableUpdateReasons::empty())
        };
        let room = self.room();
        room.update_and_save_room_info(as_whole).await.unwrap();
    }

    /// The rooms that the store has as done, and whether the list counts as whole there.
    async fn state(&self) -> (HashSet<String>, bool) {
        let store = self.client.state_store();
        let infos = store.get_room_infos(&RoomLoadSettings::All).await.unwrap();
        (done(&self.client).await, infos[0].are_members_synced())
    }
}

/// Wherever the app ends: a room is not kept as done as long as the store has its list as whole.
#[tokio::test]
async fn a_start_that_is_cut_off_leaves_no_room_as_done_whose_list_is_not_given_up() {
    let kept = Kept::new().await;
    let store = kept.client.state_store();
    // How many steps it takes depends on how fast the database is, and some may be passed over. So
    // from the beginning again until it was cut off between the two saves.
    for _ in 0..50 {
        let mut half_way = false;
        for steps in 1.. {
            assert!(steps < 200, "it never gets to its end");
            kept.has_it_as_whole().await;
            store.remove_custom_value(DONE).await.unwrap();

            let ended = cut_off_after(steps, LateMembers::default().begin(&kept.client)).await;
            // What was under way is in the store once another write is.
            let write = store.set_custom_value_no_read(b"a test's", Vec::new());
            write.await.unwrap();
            let (done, whole) = kept.state().await;
            assert!(done.is_empty() || !whole, "cut off after {steps} steps");
            half_way |= done.is_empty() && !whole;
            if ended {
                assert_eq!((done, whole), (only_this(), false));
                break;
            }
        }
        if half_way {
            return;
        }
    }
    panic!("never cut off between the two");
}

/// The store takes nothing for a while. In memory the list is given up by then.
#[tokio::test]
async fn what_could_not_be_saved_is_saved_with_the_next_look() {
    let kept = Kept::new().await;
    let store = kept.client.state_store();
    let late = LateMembers::default();
    store.close().await.unwrap();
    late.begin(&kept.client).await;
    store.reopen().await.unwrap();
    assert_eq!(kept.state().await, (HashSet::new(), true));

    // An answer that is not about this room.
    let news = RoomUpdates::default();
    late.see_who_is_encrypted(&kept.client, &news).await;
    assert_eq!(kept.state().await, (only_this(), false));
}

/// The list was given up behind the write fence, where that is not saved: the store has it as whole.
#[tokio::test]
async fn a_room_is_not_done_before_the_store_has_its_list_as_given_up() {
    let kept = Kept::new().await;
    let room = kept.room();
    encryption_is(&room, None).await;
    let fenced = Arc::new(AtomicBool::new(false));
    let late = LateMembers::fenced_by(fenced.clone());
    late.begin(&kept.client).await;
    fenced.store(true, Ordering::SeqCst);
    late.give_up_list(&room).await;
    assert!(!room.are_members_synced());
    assert_eq!(kept.state().await, (HashSet::new(), true));

    fenced.store(false, Ordering::SeqCst);
    becomes_encrypted(&late, &room).await;
    assert_eq!(kept.state().await, (only_this(), false));
}

/// If they come back to it, it is a room like any other.
#[tokio::test]
async fn a_room_that_the_user_left_while_the_app_was_closed_is_not_kept_as_done() {
    let (_server, room, late) = stage(true, 2, bob_for_eve).await;
    let client = room.client();
    let both = serde_json::to_vec(&[ROOM, "!left:localhost"]).unwrap();
    client
        .state_store()
        .set_custom_value(DONE, both)
        .await
        .unwrap();
    late.begin(&client).await;
    assert_eq!(done(&client).await, only_this());
    assert!(room.are_members_synced());
}

#[tokio::test]
async fn a_room_that_was_left_and_joined_again_is_done_anew() {
    let (server, room, late) = stage(true, 2, bob_for_eve).await;
    let client = room.client();
    late.begin(&client).await;
    about_to_send(&room).await;
    assert_eq!(done(&client).await, only_this());

    let mut news = RoomUpdates::default();
    news.left
        .insert(room.room_id().to_owned(), Default::default());
    late.see_who_is_encrypted(&client, &news).await;
    assert_eq!(done(&client).await, HashSet::new());

    answered(&late, &room, answer(&[], &[])).await;
    assert!(!room.are_members_synced());
    about_to_send(&room).await;
    assert_eq!(done(&client).await, only_this());
    assert_eq!(lists_asked_for(&server), 3);
}

/// The answer that told that the user left was missed, or came while nobody followed them.
#[tokio::test]
async fn a_room_that_was_left_in_an_answer_that_was_missed_is_done_anew() {
    for missed in [false, true] {
        let (_server, room, late) = stage(true, 2, bob_for_eve).await;
        let client = room.client();
        late.begin(&client).await;
        about_to_send(&room).await;
        assert_eq!(done(&client).await, only_this());

        let (tell, updates) = tokio::sync::broadcast::channel(1);
        let mut updates = Some(updates);
        let mut follow =
            || tokio::spawn(late.clone().follow(client.clone(), updates.take().unwrap()));
        let mut follows = None;
        if missed {
            follows = Some(follow());
            tell.send(RoomUpdates::default()).unwrap();
            while !tell.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        let stands = |joined| {
            room.update_room_info(move |mut info| {
                if joined {
                    info.mark_as_joined();
                } else {
                    info.mark_as_left();
                }
                (info, RoomInfoNotableUpdateReasons::empty())
            })
        };
        stands(false).await;
        if missed {
            for _ in 0..3 {
                tell.send(RoomUpdates::default()).unwrap();
            }
        }
        let follows = follows.unwrap_or_else(follow);
        for _ in 0..500 {
            if done(&client).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(done(&client).await, HashSet::new(), "missed: {missed}");

        stands(true).await;
        answered(&late, &room, answer(&[], &[])).await;
        assert!(!room.are_members_synced());
        assert_eq!(done(&client).await, only_this());
        follows.abort();
    }
}

/// Who comes and goes is looked at there as in an encrypted room.
#[tokio::test]
async fn as_long_as_nobody_knows_whether_a_room_is_encrypted_its_list_stays() {
    let (_server, room, late) = stage(false, 2, bob_for_eve).await;
    assert!(room.encryption_state().is_unknown());
    late.begin(&room.client()).await;
    answered(&late, &room, answer(&[], &[])).await;
    assert!(room.are_members_synced());
    assert_eq!(done(&room.client()).await, HashSet::new());
}

/// Behind the write fence nothing is saved, and nothing is taken as done.
#[tokio::test]
async fn what_the_write_fence_held_up_is_done_with_the_next_answer() {
    let (_server, room, _) = stage(true, 2, bob_for_eve).await;
    let fenced = Arc::new(AtomicBool::new(true));
    let late = LateMembers::fenced_by(fenced.clone());
    late.begin(&room.client()).await;
    assert_eq!(done(&room.client()).await, HashSet::new());
    assert!(room.are_members_synced());

    fenced.store(false, Ordering::SeqCst);
    // An answer that is not about this room.
    let news = RoomUpdates::default();
    late.see_who_is_encrypted(&room.client(), &news).await;
    assert_eq!(done(&room.client()).await, only_this());
    assert!(!room.are_members_synced());
}

/// One that cannot be read costs a fetch, and is made anew.
#[tokio::test]
async fn a_damaged_note_of_what_is_done_counts_as_none() {
    let (_server, room, late) = stage(true, 2, bob_for_eve).await;
    let client = room.client();
    let store = client.state_store();
    let damaged = b"[\"no room\", 5".to_vec();
    store.set_custom_value(DONE, damaged).await.unwrap();
    late.begin(&client).await;
    assert!(!room.are_members_synced());
    assert_eq!(done(&client).await, only_this());
}

/// Also where no room is encrypted: it would be found damaged at every start.
#[tokio::test]
async fn a_damaged_note_is_made_anew_also_if_no_room_is_encrypted() {
    let (_server, room, late) = stage(false, 2, bob_for_eve).await;
    let client = room.client();
    let store = client.state_store();
    store
        .set_custom_value(DONE, b"no list".to_vec())
        .await
        .unwrap();
    late.begin(&client).await;
    let kept = store.get_custom_value(DONE).await.unwrap();
    assert_eq!(kept.as_deref(), Some(&b"[]"[..]));
}

/// The store knows of the encryption by the time the server's answer to it is here.
#[tokio::test]
async fn a_room_that_the_user_encrypts_is_saved_once() {
    let (_server, room, late) = a_clear_room_in_a_session().await;
    encryption_is(&room, Some(encryption())).await;
    let mut saves = room.client().room_info_notable_update_receiver();
    door_with(&late).turned_encryption_on(&room).await;
    assert!(!room.are_members_synced());
    assert_eq!(done(&room.client()).await, only_this());
    assert!(saves.try_recv().is_ok());
    assert!(saves.try_recv().is_err());
}

/// The user turns encryption on. Whether that worked.
async fn the_user_encrypts(room: &Room, late: &LateMembers) -> bool {
    let (manager, mut events) = commands(&room.client(), &LeftRooms::default()).await;
    let mut manager = manager.with_door(door_with(late));
    manager.handle(ManageCmd::EnableEncryption {
        room_id: ROOM.to_owned(),
    });
    loop {
        if let ManageEvent::Done { result, .. } = next_manage(&mut events).await {
            return result.is_ok();
        }
    }
}

/// No sync answer tells of the encryption in time, so the store does not know of it. What the user
/// writes next goes to the right people all the same.
#[tokio::test]
async fn a_room_that_the_user_encrypts_has_its_list_given_up_when_that_is_told() {
    let (_server, room, late) = a_clear_room_in_a_session().await;
    assert!(the_user_encrypts(&room, &late).await);
    assert!(room.encryption_state().is_unknown());
    assert!(!room.are_members_synced());
}

/// The answer to the request is lost, say.
#[tokio::test]
async fn a_room_whose_encryption_failed_is_not_done_and_is_seen_to_if_it_is_encrypted() {
    let (server, room, late) = a_clear_room_in_a_session().await;
    drop(server);
    assert!(!the_user_encrypts(&room, &late).await);
    assert_eq!(done(&room.client()).await, HashSet::new());
    assert!(room.are_members_synced());

    becomes_encrypted(&late, &room).await;
    assert_eq!(done(&room.client()).await, only_this());
    assert!(!room.are_members_synced());
}
