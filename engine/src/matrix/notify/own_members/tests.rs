use std::collections::{HashMap, HashSet};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use tokio::sync::mpsc;

use super::super::late_news::members_came;
use super::{LateCountOutcome, LateCounts, OwnMembers, Running, Task};
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;
use crate::matrix::names::Names;
use crate::matrix::room_list::read_for_the_list;
use crate::matrix::room_list_previews::Previews;
use crate::matrix::safety::IgnoredSet;
use crate::time::Instant;

/// As a session has it, but nobody names rooms and nobody announces.
fn own_of(client: &Client) -> OwnMembers {
    OwnMembers {
        client: Some(client.clone()),
        ..OwnMembers::default()
    }
}

/// Fetches that end together are all taken in, whichever `finished` reports: one
/// in a room with unread messages asks for the counts again (from `finished` or
/// from the next `ensure`), and each room fetched has its counts looked at; a fetch
/// that failed adds nothing.
#[tokio::test]
async fn fetches_that_end_together_are_all_taken_in() {
    let quiet = matrix_sdk::ruma::room_id!("!quiet:localhost").to_owned();
    let unread = matrix_sdk::ruma::room_id!("!unread:localhost").to_owned();
    let failed = matrix_sdk::ruma::room_id!("!failed:localhost").to_owned();
    let mut own = OwnMembers::default();
    for (room, answer) in [
        (&quiet, Some(false)),
        (&unread, Some(true)),
        (&failed, None),
    ] {
        let task = own.fetching.start(room.clone());
        own.fetches.spawn(async move { (task, answer) });
    }
    for _ in 0..3 {
        tokio::task::yield_now().await;
    }
    let first = own.finished().await;
    let client = Server {
        joined: vec!["!quiet:localhost", "!unread:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let rest = own.ensure(&rooms, &LeftRooms::default());
    assert!(first || rest);
    assert!(own.fetches.is_empty() && own.fetching.rooms.is_empty());
    assert_eq!(own.late.len(), 2);
    assert!(own.late.contains_key(&quiet) && own.late.contains_key(&unread));
}

#[tokio::test]
async fn no_members_are_fetched_for_a_room_left_here() {
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!quiet:localhost");
    let client = Server {
        without_members: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    left.mark(room);
    let mut own = own_of(&client);
    own.ensure(&rooms, &left);
    assert!(own.tried.is_empty());
    assert!(own.checks.is_empty());
    assert!(own.fetches.is_empty());
    // The same room, not left: its local check runs off the loop without recounting,
    // then `ensure` promotes the missing room into a fetch.
    assert!(!own.ensure(&rooms, &LeftRooms::default()));
    assert!(own.checking.rooms.contains_key(room));
    assert!(own.tried.is_empty());
    assert!(!own.finished().await);
    assert!(own.missing.contains(room));
    assert!(!own.ensure(&rooms, &LeftRooms::default()));
    assert!(own.tried.contains(room));
    assert_eq!(own.fetches.len(), 1);
}

#[tokio::test]
async fn known_own_member_marks_fine_without_recount_or_counting_against_most() {
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!known:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    // `ensure` is non-blocking: the local store check runs in `checks`, not inline.
    assert!(!own.ensure(&rooms, &left));
    assert!(own.checking.rooms.contains_key(room));
    assert!(own.fine.is_empty());
    assert!(own.tried.is_empty());
    // A "known" outcome moves the room to `fine` without triggering a recount or
    // counting against `MOST`.
    assert!(!own.finished().await);
    assert!(own.fine.contains(room));
    assert!(own.tried.is_empty());
    assert!(own.missing.is_empty());
    assert!(own.late.is_empty());
    assert!(own.checking.rooms.is_empty());
    assert!(!own.ensure(&rooms, &left));
    assert!(own.checks.is_empty());
    assert!(own.fetches.is_empty());
}

/// What is remembered of a room where we are not any more: nothing.
fn assert_nothing_is_remembered(own: &OwnMembers) {
    let rooms = [
        &own.unruled,
        &own.to_see,
        &own.came,
        &own.fine,
        &own.tried,
        &own.missing,
    ];
    assert_eq!(rooms.map(HashSet::len), [0; 6]);
    let running = [
        &own.awaited,
        &own.checking,
        &own.fetching,
        &own.late_counting,
    ];
    assert_eq!(running.map(|of| of.rooms.len()), [0; 4]);
    assert!(own.failed_checks.is_empty() && own.panic_counts.is_empty());
    assert!(own.late.is_empty() && own.late_cached.is_empty() && own.late_stamp.is_empty());
}

#[tokio::test]
async fn nothing_is_remembered_of_a_room_once_we_are_out_of_it() {
    use matrix_sdk::ruma::room_id;

    let id = || room_id!("!known:localhost").to_owned();
    let client = Server {
        joined: vec!["!known:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let running = || Running {
        rooms: HashMap::from([(id(), 1)]),
        started: 1,
    };
    let everything = || OwnMembers {
        unruled: HashSet::from([id()]),
        to_see: HashSet::from([id()]),
        came: HashSet::from([id()]),
        awaited: running(),
        fetching: running(),
        late_counting: running(),
        fine: HashSet::from([id()]),
        tried: HashSet::from([id()]),
        checking: running(),
        missing: HashSet::from([id()]),
        failed_checks: HashMap::from([(id(), Instant::now())]),
        panic_counts: HashMap::from([(id(), 1)]),
        late: HashMap::from([(id(), HashMap::new())]),
        late_cached: HashMap::from([(id(), LateCounts::default())]),
        late_stamp: HashMap::from([(id(), (1, (1, 1), None))]),
        client: Some(client.clone()),
        ..OwnMembers::default()
    };
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    // Left here, though it looks joined still.
    let left = LeftRooms::default();
    left.mark(&id());
    let mut own = everything();
    own.forget_left(&rooms, &left);
    assert_nothing_is_remembered(&own);
    let mut own = everything();
    own.ensure(&rooms, &left);
    assert_nothing_is_remembered(&own);
    // Left wherever; and then it goes from the list, too.
    client.rooms().pop().unwrap().leave().await.unwrap();
    for rooms in [rooms, Default::default()] {
        let mut own = everything();
        own.ensure(&rooms, &LeftRooms::default());
        assert_nothing_is_remembered(&own);
    }
}

/// It goes with the change of the list, not with the next walk: by then we may be in it again.
#[tokio::test]
async fn nothing_is_remembered_of_a_room_as_soon_as_the_list_says_that_we_are_out_of_it() {
    let client = server_with(&["!known:localhost"]).client().await;
    let room = client.rooms().pop().unwrap();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    own.ensure(&listed(&client), &left);
    while !own.checks.is_empty() {
        own.finished().await;
        own.go_on(&left);
    }
    own.is_unruled(room.room_id().to_owned());
    own.came.insert(room.room_id().to_owned());
    own.changed(&room, &left);
    let kept = [&own.fine, &own.unruled, &own.to_see, &own.came];
    assert_eq!(kept.map(HashSet::len), [1; 4]);
    left.mark(room.room_id());
    own.changed(&room, &left);
    assert_nothing_is_remembered(&own);
}

/// What a task that runs for a room can answer.
#[derive(Clone, Copy, Debug)]
enum Answer {
    /// Whether the member list came.
    List(bool),
    /// The members are fetched, and whether there are unread messages.
    Fetch(bool),
    /// Whether our membership is known; nothing, as it panicked.
    Check(Option<bool>),
    /// The late messages are counted, or all of them are done with.
    Count { done: bool },
}

impl Answer {
    fn start(self, own: &mut OwnMembers, room_id: OwnedRoomId) -> Task {
        let running = match self {
            Self::List(_) => &mut own.awaited,
            Self::Fetch(_) => &mut own.fetching,
            Self::Check(_) => &mut own.checking,
            Self::Count { .. } => &mut own.late_counting,
        };
        running.start(room_id)
    }

    fn comes(self, own: &mut OwnMembers, task: Task) {
        match self {
            Self::List(came) => own.took_list::<()>(Ok((task, came))),
            Self::Fetch(unread) => {
                own.took_fetch::<()>(Some(Ok((task, Some(unread)))));
            }
            Self::Check(known) => own.took_check::<()>(Some(Ok((task, known)))),
            Self::Count { done } => {
                let outcome = LateCountOutcome {
                    counts: LateCounts {
                        late: (1, 1),
                        beside: (0, 0),
                    },
                    known: HashMap::new(),
                    done,
                };
                own.took_late::<()>(Some(Ok((task, Some(outcome)))));
            }
        }
    }
}

/// A room is left and joined again while a task runs for it, and then that one answers.
/// Another of its kind may run for the room by then, whose answer still counts.
#[test]
fn an_answer_from_before_we_left_a_room_changes_nothing_once_we_joined_it_again() {
    let id = || matrix_sdk::ruma::room_id!("!r:localhost").to_owned();
    let remembered = |own: &OwnMembers| {
        (
            (own.unruled.clone(), own.fine.clone(), own.missing.clone()),
            (own.panic_counts.clone(), own.failed_checks.clone()),
            (own.late.clone(), own.late_stamp.clone()),
            own.late_cached.get(&id()).map(|counts| counts.late),
        )
    };
    let answers = [
        Answer::List(true),
        Answer::List(false),
        Answer::Fetch(true),
        Answer::Check(Some(true)),
        Answer::Check(Some(false)),
        Answer::Check(None),
        Answer::Count { done: false },
        Answer::Count { done: true },
    ];
    let mut wrong = Vec::new();
    for answer in answers {
        for another in [false, true] {
            let mut own = OwnMembers::default();
            let old = answer.start(&mut own, id());
            own.forget_left(&Default::default(), &LeftRooms::default());
            assert_nothing_is_remembered(&own);
            own.unruled.insert(id());
            own.late.insert(id(), HashMap::new());
            own.late_stamp.insert(id(), (1, (0, 0), None));
            let new = another.then(|| answer.start(&mut own, id()));
            let before = remembered(&own);
            answer.comes(&mut own, old);
            if remembered(&own) != before {
                wrong.push(format!("{answer:?} was taken, another: {another}"));
            }
            if let Some(new) = new {
                answer.comes(&mut own, new);
                if remembered(&own) == before {
                    wrong.push(format!("{answer:?} of the new one was not taken"));
                }
            }
        }
    }
    assert_eq!(wrong, [""; 0]);
}

/// Nor is a room waited for that nobody can answer for.
#[tokio::test]
async fn a_named_room_is_given_up_when_nobody_can_answer_for_it() {
    use matrix_sdk::ruma::room_id;

    let (new, gone) = (room_id!("!new:localhost"), room_id!("!gone:localhost"));
    let client = Server {
        without_members: vec![new.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let mut own = OwnMembers {
        client: Some(client.clone()),
        ..OwnMembers::default()
    };
    own.is_unruled(new.to_owned());
    own.is_unruled(gone.to_owned());
    // The room list does not have the new one yet.
    own.ensure(&Default::default(), &left);
    assert_eq!(own.unruled, HashSet::from([new.to_owned()]));
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    own.ensure(&rooms, &left);
    let number = own.awaited.rooms[new];
    let room_id = new.to_owned();
    own.took_list::<()>(Ok((Task { room_id, number }, false)));
    assert!(own.awaited.rooms.is_empty() && own.unruled.is_empty() && own.fine.is_empty());

    for n in 0..2 * OwnMembers::MOST {
        own.is_unruled(RoomId::parse(format!("!r{n}:localhost")).unwrap());
    }
    assert_eq!(own.unruled.len(), OwnMembers::MOST);
}

/// The members of a room will not come once we are out of it.
#[tokio::test]
async fn nobody_waits_for_the_members_of_a_room_that_we_left() {
    let client = Server {
        without_members: vec!["!new:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let room = client.rooms().pop().unwrap();
    let mut wait = std::pin::pin!(members_came(room.clone()));
    let short = Duration::from_millis(100);
    assert!(tokio::time::timeout(short, wait.as_mut()).await.is_err());
    room.leave().await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), wait).await;
    assert_eq!(ended, Ok(false));
}

#[tokio::test]
async fn once_nobody_names_rooms_nobody_is_asked_for_them() {
    let id = matrix_sdk::ruma::room_id!("!r:localhost").to_owned();
    let (name, named) = mpsc::unbounded_channel();
    let mut own = OwnMembers {
        named: Some(named),
        ..OwnMembers::default()
    };
    name.send(id.clone()).unwrap();
    assert!(!own.finished().await);
    assert!(own.unruled.contains(&id));
    drop(name);
    let short = Duration::from_millis(100);
    let ended = tokio::time::timeout(short, own.finished()).await;
    assert!(ended.is_ok() && own.named.is_none());
    let idle = tokio::time::timeout(short, own.finished()).await;
    assert!(idle.is_err());
}

#[tokio::test]
async fn own_member_checks_are_bounded_and_stale_missing_rooms_are_pruned() {
    use matrix_sdk::ruma::room_id;

    let ids = [
        "!r0:localhost",
        "!r1:localhost",
        "!r2:localhost",
        "!r3:localhost",
        "!r4:localhost",
        "!r5:localhost",
    ];
    let client = Server {
        joined: ids.to_vec(),
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    // A stale room in `missing` that is no longer in `rooms` must be pruned rather
    // than blocking subsequent checks.
    own.missing
        .insert(room_id!("!vanished:localhost").to_owned());
    assert!(!own.ensure(&rooms, &left));
    assert!(own.missing.is_empty());
    assert_eq!(own.checks.len(), OwnMembers::CHECKS_AT_ONCE);
    assert_eq!(own.checking.rooms.len(), OwnMembers::CHECKS_AT_ONCE);
    while !own.checks.is_empty() {
        assert!(!own.finished().await);
        assert!(!own.ensure(&rooms, &left));
    }
    assert_eq!(own.fine.len(), ids.len());
    assert!(own.tried.is_empty());
    assert!(own.fetches.is_empty());
}

/// A fetch of a room's members that the server never answers gives its slot back
/// after its budget (one of two: the browser never gave up, and both held for good
/// kept every other room's check waiting).
#[tokio::test]
async fn a_member_fetch_the_server_never_answers_gives_its_slot_back() {
    use crate::matrix::spaces::fake;
    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } }),
        Box::new(|request| {
            request
                .path
                .ends_with("/members")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.rooms().pop().expect("the room");
    let fetched = tokio::time::timeout(
        Duration::from_secs(5),
        OwnMembers::fetch(room, Door::default(), Duration::from_millis(300)),
    )
    .await;
    assert_eq!(fetched, Ok(None), "the slot was held on");
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/members"))
    );
}

/// A4-3: A panicking local membership check for `!a:example` enters cooldown instead
/// of immediately respawning forever on the next `ensure` call.
#[tokio::test]
async fn panicked_own_member_check_backs_off_and_does_not_respawn() {
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!a:example");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    let mut own = own_of(&client);

    // 1. Panic inside `spawn_check` is caught and records a cooldown.
    own.spawn_check(room.to_owned(), async {
        panic!("synthetic own-member check panic");
    });
    assert_eq!(own.checks.len(), 1);
    assert!(!own.finished().await);
    assert!(own.checking.rooms.is_empty());
    assert!(own.failed_checks.contains_key(room));
    assert!(!own.ensure(&rooms, &left));
    assert!(
        own.checks.is_empty(),
        "panicked own-member check must not respawn during cooldown"
    );
    assert!(own.fetches.is_empty());

    // 2. Belt-and-suspenders: even an uncaught panic directly in `checks` backs off
    // the room once `checks` empties rather than respawning forever.
    own.failed_checks.clear();
    own.checking.start(room.to_owned());
    own.checks.spawn(async {
        panic!("uncaught raw check panic");
    });
    assert!(!own.finished().await);
    assert!(!own.ensure(&rooms, &left));
    assert!(
        own.checks.is_empty(),
        "uncaught own-member check panic must not respawn in a tight loop"
    );
    assert!(own.failed_checks.contains_key(room));
    assert!(!own.tried.contains(room));

    // 3. Permanent-panic cap: after `MAX_CHECK_PANICS` (3) panics for the same room,
    // it moves to `tried` permanently so it does not keep panicking every 5 minutes.
    own.failed_checks.clear();
    own.spawn_check(room.to_owned(), async {
        panic!("third own-member check panic");
    });
    assert!(!own.finished().await);
    assert!(
        own.tried.contains(room),
        "permanently panicking room must move to tried after MAX_CHECK_PANICS"
    );
    assert!(!own.failed_checks.contains_key(room));
    assert!(!own.ensure(&rooms, &left));
    assert!(own.checks.is_empty());
}

fn server_with(joined: &[&'static str]) -> Server {
    Server {
        joined: joined.to_vec(),
        ..Server::default()
    }
}

/// The rooms of `client` as the room list has them.
fn listed(client: &Client) -> Vector<RoomListItem> {
    client.rooms().into_iter().map(RoomListItem::from).collect()
}

/// Goes on as the session does until nothing is left to do; how many rooms were looked at.
async fn worked_off(own: &mut OwnMembers, left: &LeftRooms) -> usize {
    while !(own.checks.is_empty() && own.fetches.is_empty() && own.late_tasks.is_empty()) {
        own.finished().await;
        own.go_on(left);
    }
    std::mem::take(&mut own.visits)
}

/// Every check that ends starts the next one. That each of them had a walk over all rooms was
/// most of the first login of a big account: with ten times the rooms, a hundred times the work.
#[tokio::test(flavor = "multi_thread")]
async fn ten_times_the_rooms_are_ten_times_the_visits() {
    let mut visits = Vec::new();
    for rooms in [1_000, 10_000] {
        let ids: Vec<&'static str> = (0..rooms)
            .map(|n| &*Box::leak(format!("!r{n}:localhost").into_boxed_str()))
            .collect();
        let client = server_with(&ids).client().await;
        let left = LeftRooms::default();
        let mut own = own_of(&client);
        own.ensure(&listed(&client), &left);
        visits.push(worked_off(&mut own, &left).await);
        assert_eq!(own.fine.len(), rooms);
    }
    // In the walk, and when its turn came.
    assert_eq!(visits, [2 * 1_000, 2 * 10_000]);
}

/// Rooms wait for their check while one of them changes, is left and joined again, another is
/// left for good, and one comes that the list did not have.
#[tokio::test]
async fn a_room_that_waits_is_seen_as_it_is_when_its_turn_comes() {
    const ROOMS: [&str; 8] = [
        "!r0:localhost",
        "!r1:localhost",
        "!r2:localhost",
        "!r3:localhost",
        "!r4:localhost",
        "!back:localhost",
        "!gone:localhost",
        "!new:localhost",
    ];
    let client = server_with(&ROOMS).client().await;
    let room = |id: &str| client.get_room(&RoomId::parse(id).unwrap()).unwrap();
    let ordered = |ids: &[&str]| -> Vector<RoomListItem> {
        ids.iter().map(|id| RoomListItem::from(room(id))).collect()
    };
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    own.ensure(&ordered(&ROOMS[..7]), &left);
    let waits = |own: &OwnMembers| {
        let ids = own.to_check.iter();
        ids.map(ToString::to_string).collect::<Vec<_>>()
    };
    assert_eq!(waits(&own), ROOMS[4..7]);
    let (back, gone) = (room("!back:localhost"), room("!gone:localhost"));
    for room in [&back, &gone] {
        left.mark(room.room_id());
        own.changed(room, &left);
    }
    left.clear(back.room_id());
    own.changed(&back, &left);
    // The next walk is later than all of this, or before the last room came: both are right.
    worked_off(&mut own, &left).await;
    let fine = |own: &OwnMembers| {
        let mut ids: Vec<_> = own.fine.iter().map(ToString::to_string).collect();
        ids.sort_unstable();
        ids
    };
    let mut there = vec!["!back:localhost"];
    there.extend(&ROOMS[..5]);
    assert_eq!(fine(&own), there);
    own.ensure(&ordered(&ROOMS), &left);
    worked_off(&mut own, &left).await;
    there.insert(1, "!new:localhost");
    assert_eq!(fine(&own), there);
}

/// A message came without rules in a room that the list does not have yet, and then its members.
/// The next walk, before the list has the room, does not take that back: the messages would be
/// counted never.
#[tokio::test]
async fn a_room_is_seen_to_before_the_list_has_it() {
    let client = Server {
        without_members: vec!["!new:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let id = client.rooms().pop().unwrap().room_id().to_owned();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    own.is_unruled(id.clone());
    own.go_on(&left);
    let number = own.awaited.rooms[&id];
    own.ensure(&Default::default(), &left);
    let room_id = id.clone();
    Answer::List(true).comes(&mut own, Task { room_id, number });
    assert_eq!(own.whose_members_came().rooms, HashSet::from([id.clone()]));
    own.go_on(&left);
    assert!(own.unruled.is_empty() && own.late.contains_key(&id));
    own.ensure(&Default::default(), &left);
    assert!(own.late.contains_key(&id) && own.fine.contains(&id));
    left.mark(&id);
    own.ensure(&Default::default(), &left);
    assert_nothing_is_remembered(&own);
}

/// A room is named while its check is on the way. That says that we are in it, so the messages
/// are counted, and the whole list of its members is not waited for.
#[tokio::test]
async fn a_named_room_is_seen_to_when_its_check_ends() {
    let client = server_with(&["!r:localhost"]).client().await;
    let id = client.rooms().pop().unwrap().room_id().to_owned();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    own.ensure(&listed(&client), &left);
    own.is_unruled(id.clone());
    own.go_on(&left);
    assert!(own.unruled.contains(&id) && own.late.is_empty());
    worked_off(&mut own, &left).await;
    assert!(own.unruled.is_empty() && own.late.contains_key(&id));
    // Who else is there is not known by that: nothing new for the room's name.
    assert!(own.whose_members_came().rooms.is_empty());
}

/// A burst of messages without rules names a room with each of them.
#[tokio::test]
async fn a_room_that_is_named_many_times_is_looked_at_once() {
    let client = Server {
        without_members: vec!["!r:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let id = client.rooms().pop().unwrap().room_id().to_owned();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    for _ in 0..50 {
        own.is_unruled(id.clone());
    }
    own.go_on(&left);
    assert_eq!(std::mem::take(&mut own.visits), 1);
    // In the walk over the list it is seen to, too: then nothing is left to see to.
    for _ in 0..50 {
        own.is_unruled(id.clone());
    }
    own.tried.insert(id);
    own.ensure(&listed(&client), &left);
    assert_eq!(own.visits, 1);
}

/// What there is to count in a room can be said by the walk, by the members that came and by the
/// count before: it has one turn.
#[tokio::test]
async fn a_room_waits_once_for_its_messages_to_be_counted() {
    let client = server_with(&["!r:localhost"]).client().await;
    let id = client.rooms().pop().unwrap().room_id().to_owned();
    let mut own = own_of(&client);
    // (Nothing is taken from the queue while as many are counted as may be at a time.)
    for _ in 0..OwnMembers::CHECKS_AT_ONCE {
        own.late_tasks.spawn(std::future::pending());
    }
    for _ in 0..10 {
        own.unruled.insert(id.clone());
        own.fine.insert(id.clone());
        own.ensure(&listed(&client), &LeftRooms::default());
        own.members_are_known(id.clone());
        assert_eq!(own.to_count.len(), 1);
    }
}

/// A server that lists us and Bob, who is only invited, as the members of `!chat:localhost`: in
/// the room's answer it only counts them.
async fn with_bob_invited() -> (crate::matrix::spaces::fake::Server, Client) {
    use serde_json::json;

    use crate::matrix::spaces::fake;

    let mut chat = fake::joined(false, vec![]);
    chat["summary"] = json!({ "m.joined_member_count": 1, "m.invited_member_count": 1 });
    let server = fake::Server::answering(
        json!({ "join": { "!chat:localhost": chat } }),
        Box::new(|request| {
            let member = |n: u8, user: &str, content: serde_json::Value| {
                json!({
                    "type": "m.room.member", "state_key": user, "sender": fake::ME,
                    "event_id": format!("$m{n}:localhost"), "room_id": "!chat:localhost",
                    "origin_server_ts": 1, "content": content,
                })
            };
            let bob = json!({ "membership": "invite", "displayname": "Bob Rat" });
            let all = json!({ "chunk": [
                member(1, fake::ME, json!({ "membership": "join" })),
                member(2, "@bob:localhost", bob),
            ] });
            let asked = request.path.ends_with("/members");
            asked.then(|| fake::Reply::Json(all.to_string()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    (server, client)
}

/// [`Names::finished`], of something that is being read: a test does not wait for ever.
async fn a_name_is_read(names: &mut Names) {
    let read = tokio::time::timeout(Duration::from_secs(20), names.finished());
    read.await.expect("no name is being read");
}

/// The user opens a room in which a message came without rules, and with that its members are
/// there: no task here has waited for them, and still the room can be called after them now. Of
/// this the server says nothing more, so without that it would stay "2 people".
#[tokio::test(flavor = "multi_thread")]
async fn the_members_that_somebody_else_asked_for_are_told_for_the_names() {
    let (_server, client) = with_bob_invited().await;
    let room = client.rooms().pop().unwrap();
    let id = room.room_id().to_owned();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    let mut names = Names::default();
    names.look(std::iter::once(&*room), true);
    a_name_is_read(&mut names).await;
    names.go_on(&client, &left);
    assert_eq!(names.of(&room), "2 people");
    room.sync_members().await.unwrap();
    own.is_unruled(id.clone());
    own.go_on(&left);
    assert!(own.late.contains_key(&id) && own.lists.is_empty() && own.fetches.is_empty());
    // As the session does it.
    names.told(own.whose_members_came());
    names.go_on(&client, &left);
    a_name_is_read(&mut names).await;
    assert_eq!(names.of(&room), "Bob Rat");
    assert!(own.whose_members_came().rooms.is_empty());
}

/// A list of members came just before the walk over the rooms: with that the names are looked at,
/// and nothing is left over to have them read once more later.
#[tokio::test(flavor = "multi_thread")]
async fn the_members_that_came_before_a_walk_are_told_for_the_names_with_it() {
    let (_server, client) = with_bob_invited().await;
    let room = client.rooms().pop().unwrap();
    let id = room.room_id().to_owned();
    let left = LeftRooms::default();
    let (_ignore, ignored) = tokio::sync::watch::channel(IgnoredSet::default());
    let mut own = own_of(&client);
    own.is_unruled(id.clone());
    own.go_on(&left);
    let mut names = Names::default();
    room.sync_members().await.unwrap();
    let waited = async {
        while own.lists.try_join_next().is_none_or(|ended| {
            own.took_list(ended);
            false
        }) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(20), waited).await;
    waited.expect("the list of members did not come");
    assert_eq!(own.came.len(), 1);
    read_for_the_list(
        &client,
        &listed(&client),
        &left,
        &ignored,
        &mut own,
        &mut Previews::default(),
        &mut names,
    );
    assert!(own.whose_members_came().rooms.is_empty());
    a_name_is_read(&mut names).await;
    assert_eq!(names.of(&room), "Bob Rat");
}

/// More messages without rules come into a room while those before them are counted: they are
/// counted after that, without a walk over the list.
#[tokio::test]
async fn a_room_that_changed_while_it_was_counted_is_counted_again() {
    let client = server_with(&["!r:localhost"]).client().await;
    let id = client.rooms().pop().unwrap().room_id().to_owned();
    let left = LeftRooms::default();
    let mut own = own_of(&client);
    own.members_are_known(id.clone());
    assert_eq!(own.to_count.len(), 1);
    own.to_count.clear();
    for (answer, again) in [
        (Answer::Count { done: false }, 1),
        (Answer::Count { done: true }, 0),
    ] {
        let task = answer.start(&mut own, id.clone());
        // Its turn comes while it is counted: not now.
        own.to_count.push(id.clone(), ());
        own.late_tasks.spawn(std::future::pending());
        own.go_on(&left);
        assert!(own.to_count.len() == 0 && own.late_counting.rooms.contains_key(&id));
        answer.comes(&mut own, task);
        assert_eq!(own.to_count.len(), again);
        own.to_count.clear();
        own.late_tasks = Default::default();
    }
}

/// The whole worker, at a server that says of each new room that we are in it. The SDK lists such
/// a room before it has saved that, and nobody has to be asked for it then.
#[tokio::test(flavor = "multi_thread")]
async fn no_members_are_asked_for_in_a_new_room_whose_answer_says_that_we_are_in_it() {
    use serde_json::json;

    use crate::matrix::spaces::fake;
    use crate::matrix::verify::tests::worker_paths;
    use crate::matrix::{MatrixCmd, MatrixEvent, SecretStoreMode, WorkerOptions, spawn_with};

    // Fewer than a rush (`RoomsDue`): the rooms are looked at as soon as they are listed.
    const AT_ONCE: usize = 30;
    const ANSWERS: usize = 3;
    let sync = fake::syncing(|at| {
        let room = |n: usize| {
            let create = json!({ "room_version": "10" });
            let own = json!({ "membership": "join", "displayname": "Alice" });
            let room = json!({
                "initial": true,
                "name": format!("Room {n}"),
                "joined_count": 1,
                "timeline": [],
                "required_state": [
                    fake::state("m.room.create", "", create),
                    fake::state("m.room.member", fake::ME, own),
                ],
            });
            (format!("!r{n}:localhost"), room)
        };
        let new = at * AT_ONCE..(at + 1) * AT_ONCE;
        (at < ANSWERS).then(|| new.map(room).collect::<serde_json::Map<_, _>>().into())
    });
    let server = fake::Server::answering(json!({}), Box::new(sync)).await;
    let root = crate::matrix::test_folder("own-members-new");
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let (handle, mut events) = spawn_with(worker_paths(&root, "own-members-new"), options);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let all_listed = async {
        loop {
            match events.recv().await.expect("the worker stopped") {
                MatrixEvent::Rooms(rooms) if rooms.len() == ANSWERS * AT_ONCE => return,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    let listed = tokio::time::timeout(Duration::from_secs(30), all_listed).await;
    assert!(listed.is_ok(), "the rooms did not come");
    // The last of them are looked up by then, and asked for if they are to be.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let asked = server.requests().into_iter().map(|request| request.path);
    let asked: Vec<_> = asked.filter(|path| path.ends_with("/members")).collect();
    assert!(asked.is_empty(), "{} were: {asked:?}", asked.len());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// A room that we joined here, and the sync has not brought: the check waits until the SDK has
/// saved what the server says of it, but not for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_waits_for_what_the_server_says_of_a_room_and_not_for_good() {
    use matrix_sdk::config::SyncSettings;
    use serde_json::json;

    use crate::matrix::spaces::fake;

    const NEW: &str = "!new:localhost";
    // With our membership.
    let brings_it = json!({
        "next_batch": "s2",
        "rooms": { "join": { NEW: fake::joined(false, vec![]) } },
    });
    let answer = move |request: &fake::Request| {
        if request.path.ends_with("/join") {
            return Some(fake::Reply::Json(json!({ "room_id": NEW }).to_string()));
        }
        let is_second = request.path.ends_with("/sync") && request.query.contains("since=s1");
        is_second.then(|| fake::Reply::Json(brings_it.to_string()))
    };
    let server = fake::Server::answering(json!({}), Box::new(answer)).await;
    let client = fake::client(&server).await;
    let id = RoomId::parse(NEW).unwrap();
    let room = client.join_room_by_id(&id).await.unwrap();
    assert!(!room.is_state_partially_or_fully_synced());
    let (moment, long) = (Duration::from_millis(50), Duration::from_secs(20));

    let gives_up = OwnMembers::knows_us(room.clone(), moment);
    let known = tokio::time::timeout(long, gives_up).await;
    assert_eq!(known, Ok(false));

    let mut check = std::pin::pin!(OwnMembers::knows_us(room, long));
    let at_once = tokio::time::timeout(moment, &mut check).await;
    assert!(at_once.is_err(), "it did not wait: {at_once:?}");
    client.sync_once(SyncSettings::default()).await.unwrap();
    assert!(check.await);
}
