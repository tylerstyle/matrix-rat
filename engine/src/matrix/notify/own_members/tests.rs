use std::collections::{HashMap, HashSet};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use tokio::sync::mpsc;

use super::{OwnMembers, Running, Task, came_without_rules, members_came};
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;
use crate::matrix::notify::late_counts::{LateCountOutcome, LateCounts};
use crate::matrix::notify::tests::cached;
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

/// A message the SDK applied no rules to is one that came before our membership was known;
/// one that it cannot read never has any, and what is no message or our own is no news.
#[test]
fn only_a_message_of_somebody_else_that_can_be_read_came_without_rules() {
    use serde_json::json;

    let own = matrix_sdk::ruma::user_id!("@alice:localhost");
    let text = json!({ "msgtype": "m.text", "body": "hi" });
    let came = |sender: &str, content: &serde_json::Value, rules: bool| {
        came_without_rules(&cached("$1", sender, content.clone(), rules), own)
    };
    assert!(came("@bob:localhost", &text, false));
    assert!(!came("@bob:localhost", &text, true));
    assert!(!came("@alice:localhost", &text, false));
    assert!(!came("@bob:localhost", &json!({ "msgtype": 1 }), false));
    let joined = json!({
        "type": "m.room.member",
        "state_key": "@bob:localhost",
        "event_id": "$2",
        "sender": "@bob:localhost",
        "origin_server_ts": 1,
        "content": { "membership": "join" },
    });
    let joined = Raw::from_json_string(joined.to_string()).unwrap();
    assert!(!came_without_rules(
        &TimelineEvent::from_plaintext(joined),
        own
    ));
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
    let rooms = [&own.unruled, &own.fine, &own.tried, &own.missing];
    assert_eq!(rooms.map(HashSet::len), [0; 4]);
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
    own.changed(&room, &left);
    assert_eq!((own.fine.len(), own.unruled.len()), (1, 1));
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
    assert_eq!(own.whose_members_came(), std::slice::from_ref(&id));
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
    assert_eq!(own.to_count, std::slice::from_ref(&id));
    own.to_count.clear();
    for (answer, again) in [
        (Answer::Count { done: false }, 1),
        (Answer::Count { done: true }, 0),
    ] {
        let task = answer.start(&mut own, id.clone());
        // Its turn comes while it is counted: not now.
        own.to_count.push_back(id.clone());
        own.late_tasks.spawn(std::future::pending());
        own.go_on(&left);
        assert!(own.to_count.is_empty() && own.late_counting.rooms.contains_key(&id));
        answer.comes(&mut own, task);
        assert_eq!(own.to_count.len(), again);
        own.to_count.clear();
        own.late_tasks = Default::default();
    }
}
