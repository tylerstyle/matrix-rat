//! A list of members that was asked for before the room was encrypted, and comes after it.

use super::*;
use crate::matrix::own_lists::DirectChats;

/// Every list but the first has bob instead of eve, but the second is of a time before that, and on
/// its `way` until there is a permit.
fn an_old_one_on_its_way(way: &Arc<Semaphore>) -> impl Fn(usize) -> fake::Reply + use<> {
    let way = way.clone();
    move |n| match n {
        1 => fake::Reply::Held(way.clone(), list(&[(fake::ME, "join"), (EVE, "join")])),
        n => bob_for_eve(n),
    }
}

async fn until_asked(server: &fake::Server, times: usize) {
    while lists_asked_for(server) < times {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn until_unheard(late: &LateMembers) {
    for _ in 0..500 {
        if late.known().on_its_way.values().any(|list| list.unheard) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the list counts as one of which everything was heard");
}

/// Somebody who waits for the list of a room.
struct Waiting {
    comes: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<bool>,
}

impl Waiting {
    fn begin(late: &LateMembers, room: &Room) -> Self {
        let (late, room) = (late.clone(), room.clone());
        let (comes, came) = tokio::sync::oneshot::channel();
        Self {
            comes,
            task: tokio::spawn(async move { late.while_a_list_comes(&room, came).await.is_ok() }),
        }
    }

    async fn end(self, is_cut_off: bool) {
        if is_cut_off {
            self.task.abort();
            assert!(self.task.await.unwrap_err().is_cancelled());
        } else {
            self.comes.send(()).unwrap();
            assert!(self.task.await.unwrap());
        }
    }
}

/// Whatever has the SDK load the list.
#[derive(Clone, Copy, Debug)]
enum Loads {
    Door,
    /// For the names in the room.
    OpenRoom,
    /// As it does by itself when an invitation to a direct chat is accepted.
    Joining,
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_asked_for_before_the_encryption_is_not_taken_as_whole_after_it() {
    for how in [Loads::Door, Loads::OpenRoom, Loads::Joining] {
        let way = Arc::new(Semaphore::new(0));
        let (server, room, late) = stage(false, 2, an_old_one_on_its_way(&way)).await;
        encryption_is(&room, None).await;
        late.begin(&room.client()).await;
        give_up(&room);
        let (timelines, _events, _watches) =
            live_timelines_of(room.client(), &LeftRooms::default());
        let mut timelines = timelines.with_late_members(late.clone());
        let (loaded, door, late_too) = (room.clone(), door_with(&late), late.clone());
        match how {
            Loads::Door => {
                let limit = Duration::from_secs(20);
                tokio::spawn(async move { door.load_members(&loaded, limit).await.is_ok() });
            }
            Loads::OpenRoom => {
                timelines
                    .handle(MatrixCmd::OpenRoom {
                        room_id: ROOM.to_owned(),
                        generation: 1,
                    })
                    .await;
            }
            Loads::Joining => {
                tokio::spawn(async move {
                    let direct = DirectChats::default().with_late_members(late_too);
                    let (client, id) = (loaded.client(), loaded.room_id());
                    direct
                        .joining(&client, id, loaded.sync_members())
                        .await
                        .is_ok()
                });
            }
        }
        until_asked(&server, 2).await;
        becomes_encrypted(&late, &room).await;
        // Whatever becomes of the app now.
        assert_eq!(done(&room.client()).await, HashSet::new(), "{how:?}");

        way.add_permits(1);
        until_done(&room).await;
        about_to_send(&room).await;
        bob_came_and_eve_went(&room).await;
        assert_eq!(lists_asked_for(&server), 3, "{how:?}");
        assert!(late.known().on_its_way.is_empty());
    }
}

/// While it is not known, those who come are looked at. Then it is known for a while that it is not.
#[tokio::test]
async fn a_list_asked_for_while_nothing_was_known_of_the_encryption_is_not_taken_either() {
    let way = Arc::new(Semaphore::new(0));
    let (server, room, late) = stage(false, 2, an_old_one_on_its_way(&way)).await;
    late.begin(&room.client()).await;
    give_up(&room);
    assert!(room.encryption_state().is_unknown());
    let loads = tokio::spawn({
        let (room, door) = (room.clone(), door_with(&late));
        async move { door.load_members(&room, Duration::from_secs(20)).await }
    });
    until_asked(&server, 2).await;
    encryption_is(&room, None).await;
    let news = [member_event(BOB, "join"), member_event(EVE, "leave")];
    answered(&late, &room, answer(&news, &[])).await;
    becomes_encrypted(&late, &room).await;
    way.add_permits(1);
    assert!(loads.await.unwrap().is_ok());
    about_to_send(&room).await;
    bob_came_and_eve_went(&room).await;
}

/// The same, but the answers of that time are missed: too many came at once, or the task that follows
/// them ended by a crash and was started again.
#[tokio::test]
async fn a_list_that_was_on_its_way_while_answers_were_missed_is_not_taken() {
    for starts_anew in [false, true] {
        let way = Arc::new(Semaphore::new(0));
        let (server, room, late) = stage(false, 2, an_old_one_on_its_way(&way)).await;
        let client = room.client();
        late.begin(&client).await;
        give_up(&room);
        let (tell, updates) = tokio::sync::broadcast::channel(1);
        let mut follows = tokio::spawn(late.clone().follow(client.clone(), updates));
        tell.send(RoomUpdates::default()).unwrap();
        while !tell.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let loads = tokio::spawn({
            let (room, door) = (room.clone(), door_with(&late));
            async move { door.load_members(&room, Duration::from_secs(20)).await }
        });
        until_asked(&server, 2).await;
        // For a while the room was known as not encrypted, and bob came and eve went.
        encryption_is(&room, Some(encryption())).await;
        if starts_anew {
            follows.abort();
            assert!((&mut follows).await.is_err());
            follows = tokio::spawn(late.clone().follow(client.clone(), tell.subscribe()));
        } else {
            for _ in 0..3 {
                tell.send(RoomUpdates::default()).unwrap();
            }
        }
        // (By then it has looked at the rooms.)
        until_unheard(&late).await;
        assert_eq!(done(&client).await, HashSet::new(), "anew: {starts_anew}");

        way.add_permits(1);
        assert!(loads.await.unwrap().is_ok());
        assert_eq!(done(&client).await, only_this());
        about_to_send(&room).await;
        bob_came_and_eve_went(&room).await;
        follows.abort();
    }
}

/// Two wait for one list, and it was asked for before the encryption. The second goes on waiting
/// after the first.
#[tokio::test]
async fn a_room_is_not_done_as_long_as_anybody_waits_for_its_old_list() {
    for (first_is_cut_off, second_is_cut_off) in [(false, false), (true, false), (false, true)] {
        let (_server, room, late) = a_clear_room_in_a_session().await;
        let client = room.client();
        let first = Waiting::begin(&late, &room);
        while late.known().on_its_way.is_empty() {
            tokio::task::yield_now().await;
        }
        becomes_encrypted(&late, &room).await;
        // The second asks when the room is known as encrypted, and is handed the same list.
        let second = Waiting::begin(&late, &room);
        while late.known().on_its_way[room.room_id()].waiting < 2 {
            tokio::task::yield_now().await;
        }
        first.end(first_is_cut_off).await;
        late.see_to_if_encrypted(&room).await;
        assert!(late.comes_unheard(room.room_id()));
        assert_eq!(done(&client).await, HashSet::new());

        second.end(second_is_cut_off).await;
        assert!(late.known().on_its_way.is_empty());
        late.see_to_if_encrypted(&room).await;
        assert_eq!(done(&client).await, only_this());
        assert!(!room.are_members_synced());
    }
}

/// It is known all the time that the room may be encrypted: the list is loaded once.
#[tokio::test]
async fn a_list_that_was_on_its_way_while_everybody_was_heard_is_taken() {
    let way = Arc::new(Semaphore::new(0));
    let (server, room, late) = stage(false, 2, an_old_one_on_its_way(&way)).await;
    late.begin(&room.client()).await;
    give_up(&room);
    let loads = tokio::spawn({
        let (room, door) = (room.clone(), door_with(&late));
        async move { door.load_members(&room, Duration::from_secs(20)).await }
    });
    until_asked(&server, 2).await;
    becomes_encrypted(&late, &room).await;
    assert_eq!(done(&room.client()).await, only_this());
    way.add_permits(1);
    assert!(loads.await.unwrap().is_ok());
    assert!(room.are_members_synced());
    assert_eq!(lists_asked_for(&server), 2);
}

/// The write fence goes up just as the list came: the store has it as whole.
#[tokio::test]
async fn a_list_from_before_the_encryption_that_could_not_be_given_up_is_so_with_the_next_look() {
    let way = Arc::new(Semaphore::new(0));
    let lists = an_old_one_on_its_way(&way);
    let kept = Kept::with_lists(move |n| lists(n + 1)).await;
    let room = kept.room();
    encryption_is(&room, None).await;
    let fenced = Arc::new(AtomicBool::new(false));
    let late = LateMembers::fenced_by(fenced.clone());
    late.begin(&kept.client).await;
    give_up(&room);
    let loads = tokio::spawn({
        let (room, door) = (room.clone(), door_with(&late));
        async move { door.load_members(&room, Duration::from_secs(20)).await }
    });
    until_asked(&kept.server, 1).await;
    becomes_encrypted(&late, &room).await;
    fenced.store(true, Ordering::SeqCst);
    way.add_permits(1);
    assert!(loads.await.unwrap().is_ok());
    assert_eq!(kept.state().await, (HashSet::new(), true));

    fenced.store(false, Ordering::SeqCst);
    // An answer that is not about this room.
    let news = RoomUpdates::default();
    late.see_who_is_encrypted(&kept.client, &news).await;
    assert_eq!(kept.state().await, (only_this(), false));
}

/// Whoever asked for it does not wait to the end.
#[tokio::test]
async fn a_room_is_done_with_the_next_look_if_nobody_waits_for_its_old_list_any_more() {
    let way = Arc::new(Semaphore::new(0));
    let (server, room, late) = stage(false, 2, an_old_one_on_its_way(&way)).await;
    encryption_is(&room, None).await;
    late.begin(&room.client()).await;
    give_up(&room);
    let loads = tokio::spawn({
        let (room, door) = (room.clone(), door_with(&late));
        async move { door.load_members(&room, Duration::from_secs(20)).await }
    });
    until_asked(&server, 2).await;
    becomes_encrypted(&late, &room).await;
    assert_eq!(done(&room.client()).await, HashSet::new());
    loads.abort();
    assert!(loads.await.is_err());

    let news = RoomUpdates::default();
    late.see_who_is_encrypted(&room.client(), &news).await;
    assert_eq!(done(&room.client()).await, only_this());
    about_to_send(&room).await;
    bob_came_and_eve_went(&room).await;
}

/// What waits for a list is part of many commands, and these lie on the worker's stack as they begin
/// (see `while_a_list_comes`). So the work is on the heap.
#[tokio::test]
async fn what_waits_for_a_list_is_small_however_large_the_work_is() {
    const BUDGET: usize = 4096;
    let (_server, room, late) = a_clear_room_in_a_session().await;
    let (client, door) = (room.client(), door_with(&late));
    let direct = DirectChats::default().with_late_members(late.clone());
    let large = async || {
        let held = [0u8; 64 * 1024];
        tokio::task::yield_now().await;
        std::hint::black_box(&held).len()
    };
    let by_itself = std::mem::size_of_val(&large());
    assert!(by_itself >= 64 * 1024, "{by_itself}");
    // Only measured: nothing is polled.
    for (what, size) in [
        (
            "while_a_list_comes",
            std::mem::size_of_val(&late.while_a_list_comes(&room, large())),
        ),
        (
            "joining",
            std::mem::size_of_val(&direct.joining(&client, room.room_id(), large())),
        ),
        (
            "load_members",
            std::mem::size_of_val(&door.load_members(&room, Duration::from_secs(1))),
        ),
        (
            "see_to_if_encrypted",
            std::mem::size_of_val(&late.see_to_if_encrypted(&room)),
        ),
    ] {
        assert!(
            size <= BUDGET,
            "{what} is {size} bytes: is the work on the heap?"
        );
    }
}
