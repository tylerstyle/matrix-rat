//! The door on its own: what it refuses, what it waits for and for how long.

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::{RoomId, user_id};
use matrix_sdk::{Room, RoomState};
use matrix_sdk_ui::RoomListService;
use serde_json::json;

use crate::matrix::direct::{Blocked, Door, GivenUp};
use crate::matrix::fence::Unfenced;
use crate::matrix::late_devices::tests::{self as devices, nobody_has_any, room_of};
use crate::matrix::late_members::LateMembers;
use crate::matrix::left::LeftRooms;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixHandle};
use crate::time::Instant;
use crate::wakers::now;

/// Encrypted, with somebody else in it.
const SECRET: &str = "!secret:localhost";
/// Not encrypted.
const OPEN: &str = "!open:localhost";

/// Long enough for whatever is not to be waited for.
const LONG: Duration = Duration::from_secs(60);

/// A door with all that it asks, and the handle that moves its fence.
struct Stage {
    devices: devices::Stage,
    left: LeftRooms,
    handle: MatrixHandle,
    _commands: tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
    door: Door,
}

impl Stage {
    /// The room list never comes; it is waited for `patience`. The server answers a question for
    /// devices with `answer`.
    async fn new(patience: Duration, answer: devices::Answer) -> Self {
        let them = user_id!("@them:localhost");
        let rooms = json!({
            SECRET: room_of(true, &[them]),
            OPEN: room_of(false, &[them]),
        });
        let devices = devices::Stage::new(rooms, answer).await;
        let (handle, commands) = MatrixHandle::for_test();
        let list = RoomListService::new(devices.client.clone()).await.unwrap();
        let left = LeftRooms::default();
        let door = Door::new(
            Some((Arc::new(list), patience)),
            LateMembers::fenced_by(handle.fenced.clone()),
            devices.devices.clone(),
            left.clone(),
            Unfenced::of(&handle.fence_is_up),
        );
        let stage = Self {
            devices,
            left,
            handle,
            _commands: commands,
            door,
        };
        let open = stage.room(OPEN);
        let known = open.latest_encryption_state().await.unwrap();
        assert!(!known.is_encrypted() && !known.is_unknown());
        assert_eq!(open.state(), RoomState::Joined);
        stage
    }

    /// One that waits for no list, at a server that answers.
    async fn quick() -> Self {
        Self::new(Duration::ZERO, Box::new(|_| nobody_has_any())).await
    }

    fn room(&self, id: &str) -> Room {
        let id = <&RoomId>::try_from(id).unwrap();
        self.devices.client.get_room(id).unwrap()
    }

    /// How often the server was asked for devices since its request number `from`.
    fn asked(&self, from: usize) -> usize {
        self.devices.asked(from).len()
    }

    fn requests(&self) -> usize {
        self.devices.server.requests().len()
    }
}

/// What nothing can be done about is said at once, also while there would be something to wait
/// for.
#[tokio::test]
async fn what_may_not_go_out_is_refused_at_once() {
    for paused in [false, true] {
        for blocked in [Blocked::Over, Blocked::Fenced, Blocked::NotJoined] {
            let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
            let room = stage.room(SECRET);
            match blocked {
                Blocked::Over => stage.door.end(),
                Blocked::Fenced => stage.handle.arm_write_fence(),
                Blocked::NotJoined => stage.left.mark(room.room_id()),
                Blocked::Paused => unreachable!(),
            }
            if paused && blocked != Blocked::NotJoined {
                stage.door.pause();
            }
            let refused = Some(Err(blocked));
            let label = format!("{blocked:?}, paused: {paused}");
            assert_eq!(
                now(pin!(stage.door.before_direct(&room, LONG))).await,
                refused,
                "{label}"
            );
            assert_eq!(
                now(pin!(stage.door.before_fast(&room, LONG))).await,
                refused,
                "{label}"
            );
            assert_eq!(stage.door.check_live(&room), Err(blocked), "{label}");
            assert_eq!(stage.door.check_begin(&room), Err(blocked), "{label}");
            // (Which room it is does not matter to what is asked for the session alone.)
            let session = match blocked {
                Blocked::NotJoined => Ok(()),
                Blocked::Over | Blocked::Fenced | Blocked::Paused => Err(blocked),
            };
            assert_eq!(stage.door.check_session(), session, "{label}");
        }
    }
}

/// An end is one for good: a resume that comes late does not open the door again.
#[tokio::test]
async fn after_the_end_of_the_session_nothing_opens_the_door_again() {
    let stage = Stage::quick().await;
    stage.door.pause();
    stage.door.end();
    stage.door.resume(1);
    stage.door.sync_is(true, 1);
    assert_eq!(stage.door.check_session(), Err(Blocked::Over));
}

/// A page that wakes up has first its place again and then goes on; or the other way round.
#[tokio::test]
async fn the_door_opens_when_the_pause_is_over_and_the_fence_down() {
    let stage = Stage::quick().await;
    let door = &stage.door;
    let room = stage.room(OPEN);
    assert_eq!(now(pin!(door.opens(&room))).await, Some(Ok(())));
    for fence_first in [true, false] {
        stage.handle.arm_write_fence();
        door.pause();
        let mut opens = pin!(door.opens(&room));
        assert!(now(opens.as_mut()).await.is_none());
        match fence_first {
            true => stage.handle.disarm_write_fence(),
            false => door.resume(1),
        }
        assert!(now(opens.as_mut()).await.is_none(), "{fence_first}");
        match fence_first {
            true => door.resume(1),
            false => stage.handle.disarm_write_fence(),
        }
        assert_eq!(now(opens).await, Some(Ok(())), "{fence_first}");
    }
}

/// There is nothing to wait for any more then, and no end to it: nobody goes on with what needs a
/// session, whether they came before the end or after it.
#[tokio::test]
async fn the_end_of_the_session_lets_nobody_through_who_waits_for_the_door_to_open() {
    for fenced in [false, true] {
        let stage = Stage::quick().await;
        let door = &stage.door;
        let room = stage.room(OPEN);
        door.pause();
        if fenced {
            door.resume(1);
            stage.handle.arm_write_fence();
        }
        let mut before = pin!(door.opens(&room));
        assert!(now(before.as_mut()).await.is_none());
        door.end();
        assert!(now(before.as_mut()).await.is_none(), "fenced: {fenced}");
        door.resume(2);
        stage.handle.disarm_write_fence();
        assert!(now(before).await.is_none(), "fenced: {fenced}");
        assert!(now(pin!(door.opens(&room))).await.is_none());
    }
}

/// What waits for a room is in vain once the user has left it. Nobody waits for that to be said if
/// it is known before.
#[tokio::test]
async fn the_door_does_not_open_for_a_room_that_was_left() {
    for left_before in [true, false] {
        let stage = Stage::quick().await;
        let door = &stage.door;
        let room = stage.room(OPEN);
        door.pause();
        let gone = Some(Err(Blocked::NotJoined));
        if left_before {
            stage.left.mark(room.room_id());
            assert_eq!(now(pin!(door.opens(&room))).await, gone);
            continue;
        }
        let mut opens = pin!(door.opens(&room));
        assert!(now(opens.as_mut()).await.is_none());
        stage.left.mark(room.room_id());
        door.resume(1);
        assert_eq!(now(opens).await, gone);
    }
}

/// What takes its time before it can be sent may begin while the page is paused.
#[tokio::test]
async fn a_pause_does_not_keep_anything_from_being_made_ready() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    stage.door.pause();
    assert_eq!(stage.door.check_live(&room), Err(Blocked::Paused));
    assert_eq!(stage.door.check_begin(&room), Ok(()));
}

/// When a page comes back, what it had under way goes on before the session does.
#[tokio::test]
async fn the_end_of_a_pause_is_waited_for_but_not_for_ever() {
    let stage = Stage::quick().await;
    let room = stage.room(OPEN);
    stage.door.pause();
    {
        let mut waits = pin!(stage.door.before_direct(&room, LONG));
        assert!(now(waits.as_mut()).await.is_none(), "it went while paused");
        stage.door.resume(1);
        let goes = tokio::time::timeout(Duration::from_secs(5), waits).await;
        assert_eq!(goes.expect("the end of the pause was not heard"), Ok(()));
    }

    stage.door.pause();
    let limit = Duration::from_millis(600);
    let started = Instant::now();
    let refused = stage.door.before_direct(&room, limit).await;
    assert_eq!(refused, Err(Blocked::Paused));
    let took = started.elapsed();
    assert!(took >= limit && took < limit * 5, "{took:?}");
}

/// The page may be paused while the door still finds out for whom something is. Nothing goes then
/// either, and what was found before the pause is not enough after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_that_begins_while_the_door_waits_holds_as_well() {
    let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
    let room = stage.room(SECRET);
    let from = stage.requests();
    let limit = Duration::from_secs(3);
    let door = stage.door.clone();
    let waits = tokio::spawn(async move { door.before_direct(&room, limit).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    stage.door.pause();
    // (The list alone would have been waited for until now.)
    tokio::time::sleep(Duration::from_millis(2_300)).await;
    assert!(!waits.is_finished(), "it went while paused");
    assert_eq!(stage.asked(from), 0, "somebody was asked for while paused");
    let resumed = Instant::now();
    stage.door.resume(1);
    assert_eq!(waits.await.unwrap(), Ok(()));
    assert_eq!(stage.asked(from), 1);
    let took = resumed.elapsed();
    assert!(
        took >= limit / 2,
        "the list was not waited for anew: {took:?}"
    );
}

/// Whoever waits is told at once when the fence goes up: the page may be frozen a moment later.
#[tokio::test]
async fn whoever_waits_hears_that_the_fence_goes_up() {
    for paused in [false, true] {
        let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
        let room = stage.room(SECRET);
        if paused {
            stage.door.pause();
        }
        let mut waits = pin!(stage.door.before_direct(&room, LONG));
        assert!(now(waits.as_mut()).await.is_none());
        stage.handle.arm_write_fence();
        let told = tokio::time::timeout(Duration::from_secs(5), waits).await;
        let label = format!("paused: {paused}");
        assert_eq!(told.expect(&label), Err(Blocked::Fenced), "{label}");
    }
}

/// A room list that does not come takes nothing from the time for the devices, and all of it ends
/// within the limit. Then the message goes.
#[tokio::test]
async fn a_list_that_does_not_come_leaves_time_to_ask_for_the_devices() {
    for silent in [false, true] {
        let answer = move || match silent {
            true => fake::Reply::Never,
            false => nobody_has_any(),
        };
        let stage = Stage::new(LONG, Box::new(move |_| answer())).await;
        let room = stage.room(SECRET);
        // (As they are while something is written.)
        room.send_queue().set_enabled(true);
        let (from, limit) = (stage.requests(), Duration::from_millis(1_500));
        let started = Instant::now();
        assert_eq!(stage.door.before_direct(&room, limit).await, Ok(()));
        let took = started.elapsed();
        assert_eq!(stage.asked(from), 1, "silent: {silent}");
        assert!(took >= limit / 2, "the list was not waited for: {took:?}");
        assert!(took < limit * 2, "{took:?}");
    }
}

/// While a call rings somebody waits at the other end.
#[tokio::test]
async fn what_has_to_go_fast_does_not_wait_for_the_list() {
    let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
    let room = stage.room(SECRET);
    let from = stage.requests();
    let goes = stage.door.before_fast(&room, LONG);
    let goes = tokio::time::timeout(Duration::from_secs(10), goes).await;
    assert_eq!(goes.expect("it waited for the list"), Ok(()));
    assert_eq!(stage.asked(from), 1, "but the devices are asked for");
}

/// In a room that is not encrypted everybody can read everything.
#[tokio::test]
async fn for_a_room_that_is_not_encrypted_nobody_is_waited_for_or_asked_for() {
    let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
    let from = stage.requests();
    let room = stage.room(OPEN);
    let goes = now(pin!(stage.door.before_direct(&room, LONG))).await;
    assert_eq!(goes, Some(Ok(())));
    assert_eq!(stage.requests(), from);
}

/// The sync may be down for hours while messages can still be sent: only the first ones wait for
/// it, until it is up again.
#[tokio::test]
async fn the_list_is_waited_for_once_in_an_outage_and_once_when_it_ends() {
    let patience = Duration::from_millis(600);
    let stage = Stage::new(patience, Box::new(|_| nobody_has_any())).await;
    let room = stage.room(SECRET);
    let took = async || {
        let started = Instant::now();
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        started.elapsed()
    };
    let half = patience / 2;
    assert!(took().await >= half, "at the start");
    assert!(took().await < half, "a second message waited again");
    for through in [true, false, true] {
        stage.door.sync_is(through, 0);
        assert!(took().await >= half, "through: {through}");
        // (The loop says so at each of its turns.)
        stage.door.sync_is(through, 0);
        assert!(took().await < half, "through: {through}, told again");
    }
    stage.door.pause();
    stage.door.resume(1);
    assert!(took().await >= half, "after a pause");
}

/// An agent may send many messages one after the other: the server is not asked before each.
#[tokio::test]
async fn devices_are_asked_for_once_in_an_outage_and_once_when_it_ends() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    let asked = async || {
        let from = stage.requests();
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        stage.asked(from)
    };
    assert_eq!([asked().await, asked().await], [1, 0], "at the start");
    for through in [true, false, true] {
        stage.door.sync_is(through, 0);
        assert_eq!([asked().await, asked().await], [1, 0], "{through}");
        stage.door.sync_is(through, 0);
        assert_eq!(asked().await, 0, "{through}, told again");
    }
    stage.door.pause();
    stage.door.resume(1);
    assert_eq!([asked().await, asked().await], [1, 0], "after a pause");
}

/// A pause ends with a start of the sync. What the loop says of that at its next turn is no news,
/// and what was asked for in between holds until the sync has answers.
#[tokio::test]
async fn a_pause_and_the_start_of_the_sync_after_it_are_one_outage() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    let asked = async || {
        let from = stage.requests();
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        stage.asked(from)
    };
    stage.door.sync_is(true, 0);
    assert_eq!(asked().await, 1);
    stage.door.pause();
    stage.door.resume(1);
    assert_eq!(asked().await, 1, "after the pause");
    stage.door.sync_is(false, 1);
    assert_eq!(asked().await, 0, "once more in the same outage");
    stage.door.sync_is(true, 1);
    assert_eq!([asked().await, asked().await], [1, 0], "after the outage");
}

/// The sync may be down for hours, and started again and again. Each start may be the one that
/// ends the outage, so the devices are asked for once more. But not every start has messages wait
/// for the room list.
#[tokio::test]
async fn a_start_of_the_sync_has_the_devices_asked_for_and_nobody_wait_for_the_list() {
    let patience = Duration::from_millis(600);
    let stage = Stage::new(patience, Box::new(|_| nobody_has_any())).await;
    let room = stage.room(SECRET);
    let goes = async || {
        let (from, started) = (stage.requests(), Instant::now());
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        let waited = started.elapsed() >= patience / 2;
        (stage.asked(from), waited)
    };
    stage.door.sync_is(true, 0);
    assert_eq!(goes().await, (1, true));
    // It fails, and is started at the same turn of the loop.
    stage.door.sync_is(false, 1);
    assert_eq!([goes().await, goes().await], [(1, true), (0, false)]);
    for starts in 2..4 {
        stage.door.sync_is(false, starts);
        assert_eq!([goes().await, goes().await], [(1, false), (0, false)]);
    }
}

/// The session may end while the door is just about to find out for whom something is.
#[tokio::test]
async fn nobody_is_looked_for_once_the_session_is_over() {
    let stage = Stage::quick().await;
    let answer = |request: &fake::Request| {
        let people = || fake::Reply::Json(json!({ "chunk": [] }).to_string());
        request.path.ends_with("/members").then(people)
    };
    let rooms = json!({ "join": { SECRET: room_of(true, &[]) } });
    let server = fake::Server::answering(rooms, Box::new(answer)).await;
    let client = fake::impatient_client(&server, Duration::from_secs(5)).await;
    let room = client.get_room(<&RoomId>::try_from(SECRET).unwrap());
    let room = room.unwrap();
    room.sync_members().await.unwrap();
    assert!(room.are_members_synced());
    // (Never started, so a look at the room gives its list of members up.)
    let list = RoomListService::new(client).await.unwrap();
    let door = Door::new(
        None,
        LateMembers::new(stage.handle.fenced.clone(), Arc::new(list)),
        stage.devices.devices.clone(),
        stage.left.clone(),
        Unfenced::never(),
    );
    door.end();
    for _ in 0..30 {
        door.learn_whom_it_is_for(&room, LONG, true).await;
        assert!(room.are_members_synced(), "the room was looked at");
    }
}

/// A question without an answer has told nothing: the next message asks again.
#[tokio::test]
async fn a_question_without_an_answer_is_asked_again_before_the_next_message() {
    let answer = |_: &fake::Request| fake::Reply::Status(400, "{}".to_owned());
    let stage = Stage::new(Duration::ZERO, Box::new(answer)).await;
    let room = stage.room(SECRET);
    for _ in 0..2 {
        let from = stage.requests();
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        assert_eq!(stage.asked(from), 1);
    }
}

/// What is on its way is given up at the fence, before anything of it is written down, and when it
/// takes too long.
#[tokio::test]
async fn a_sending_is_given_up_at_the_fence_and_at_its_limit() {
    let stage = Stage::quick().await;
    let never = std::future::pending::<()>;
    let short = Duration::from_millis(50);
    assert_eq!(
        stage.door.send(short, never()).await,
        Err(GivenUp::TimedOut)
    );
    assert_eq!(stage.door.send(short, async { 7 }).await, Ok(7));

    let mut sending = pin!(stage.door.send(LONG, never()));
    assert!(now(sending.as_mut()).await.is_none());
    stage.handle.arm_write_fence();
    assert_eq!(now(sending.as_mut()).await, Some(Err(GivenUp::Fenced)));
    // Also if its answer is there at the same time, and if it only begins now.
    let sent = stage.door.send(LONG, async { 7 }).await;
    assert_eq!(sent, Err(GivenUp::Fenced));
}
