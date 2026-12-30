//! The door on its own: what it refuses, what it waits for and for how long.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::{RoomId, user_id};
use matrix_sdk::{Room, RoomState};
use matrix_sdk_ui::RoomListService;
use serde_json::json;
use tokio::sync::Semaphore;

use crate::matrix::direct::members::AT_ONCE;
use crate::matrix::direct::{Blocked, Door, GivenUp};
use crate::matrix::late_devices::tests::{self as devices, nobody_has_any, room_of};
use crate::matrix::late_members::LateMembers;
use crate::matrix::left::LeftRooms;
use crate::matrix::outbox::{ByHand, Devices, Input};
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
    session: ByHand,
    door: Door,
}

impl Stage {
    /// At the start of a session whose sync never answers by itself; that is waited for `patience`. The
    /// server answers a question for devices with `answer`.
    async fn new(patience: Duration, answer: devices::Answer) -> Self {
        let them = user_id!("@them:localhost");
        let rooms = json!({
            SECRET: room_of(true, &[them]),
            OPEN: room_of(false, &[them]),
        });
        let devices = devices::Stage::new(rooms, answer).await;
        let (handle, commands) = MatrixHandle::for_test();
        let left = LeftRooms::default();
        let session = ByHand::new(&handle.fence_is_up, patience);
        let door = Door::new(
            session.outbox(),
            LateMembers::fenced_by(handle.fenced.clone()),
            devices
                .devices
                .clone()
                .behind(handle.fence_is_up.subscribe()),
            left.clone(),
        );
        let stage = Self {
            devices,
            left,
            handle,
            _commands: commands,
            session,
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
        for blocked in [
            Blocked::Over,
            Blocked::Broken,
            Blocked::Fenced,
            Blocked::NotJoined,
        ] {
            let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
            let room = stage.room(SECRET);
            match blocked {
                Blocked::Over => stage.session.ends(),
                Blocked::Broken => stage.session.breaks_for_good(),
                Blocked::Fenced => stage.handle.arm_write_fence(),
                Blocked::NotJoined => stage.left.mark(room.room_id()),
                Blocked::Paused | Blocked::NotReady => unreachable!(),
            }
            if paused && blocked != Blocked::NotJoined {
                stage.session.pause();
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
                Blocked::Over
                | Blocked::Broken
                | Blocked::Fenced
                | Blocked::Paused
                | Blocked::NotReady => Err(blocked),
            };
            assert_eq!(stage.door.check_session(), session, "{label}");
        }
    }
}

/// An end is one for good: a resume that comes late does not open the door again.
#[tokio::test]
async fn after_the_end_of_the_session_nothing_opens_the_door_again() {
    let stage = Stage::quick().await;
    stage.session.pause();
    stage.session.ends();
    stage.session.resume();
    stage.session.comes_back();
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
        stage.session.pause();
        let mut opens = pin!(door.opens(&room));
        assert!(now(opens.as_mut()).await.is_none());
        match fence_first {
            true => stage.handle.disarm_write_fence(),
            false => stage.session.resume(),
        }
        assert!(now(opens.as_mut()).await.is_none(), "{fence_first}");
        match fence_first {
            true => stage.session.resume(),
            false => stage.handle.disarm_write_fence(),
        }
        assert_eq!(now(opens).await, Some(Ok(())), "{fence_first}");
    }
}

/// There is nothing to wait for any more then, and no end to it: nobody goes on with what needs a
/// session, whether they came before the end or after it. What becomes of the room by then is not told
/// any more either, but it is to who comes and is not in it.
#[tokio::test]
async fn the_end_of_the_session_lets_nobody_through_who_waits_for_the_door_to_open() {
    for fenced in [false, true] {
        let stage = Stage::quick().await;
        let door = &stage.door;
        let room = stage.room(OPEN);
        stage.session.pause();
        if fenced {
            stage.session.resume();
            stage.handle.arm_write_fence();
        }
        let mut before = pin!(door.opens(&room));
        assert!(now(before.as_mut()).await.is_none());
        stage.session.ends();
        assert!(now(before.as_mut()).await.is_none(), "fenced: {fenced}");
        assert!(now(pin!(door.opens(&room))).await.is_none());
        stage.left.mark(room.room_id());
        stage.session.resume();
        stage.handle.arm_write_fence();
        stage.handle.disarm_write_fence();
        assert!(now(before).await.is_none(), "fenced: {fenced}");
        let gone = Some(Err(Blocked::NotJoined));
        assert_eq!(now(pin!(door.opens(&room))).await, gone);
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
        stage.session.pause();
        let gone = Some(Err(Blocked::NotJoined));
        if left_before {
            stage.left.mark(room.room_id());
            assert_eq!(now(pin!(door.opens(&room))).await, gone);
            continue;
        }
        let mut opens = pin!(door.opens(&room));
        assert!(now(opens.as_mut()).await.is_none());
        stage.left.mark(room.room_id());
        stage.session.resume();
        assert_eq!(now(opens).await, gone);
    }
}

/// What takes its time before it can be sent may begin while the page is paused.
#[tokio::test]
async fn a_pause_does_not_keep_anything_from_being_made_ready() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    stage.session.pause();
    assert_eq!(stage.door.check_live(&room), Err(Blocked::Paused));
    assert_eq!(stage.door.check_begin(&room), Ok(()));
}

/// When a page comes back, what it had under way goes on before the session does.
#[tokio::test]
async fn the_end_of_a_pause_is_waited_for_but_not_for_ever() {
    let stage = Stage::quick().await;
    let room = stage.room(OPEN);
    stage.session.pause();
    {
        let mut waits = pin!(stage.door.before_direct(&room, LONG));
        assert!(now(waits.as_mut()).await.is_none(), "it went while paused");
        stage.session.resume();
        let goes = tokio::time::timeout(Duration::from_secs(5), waits).await;
        assert_eq!(goes.expect("the end of the pause was not heard"), Ok(()));
    }

    stage.session.pause();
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
    stage.session.pause();
    // (The list alone would have been waited for until now.)
    tokio::time::sleep(Duration::from_millis(2_300)).await;
    assert!(!waits.is_finished(), "it went while paused");
    assert_eq!(stage.asked(from), 0, "somebody was asked for while paused");
    let resumed = Instant::now();
    stage.session.resume();
    assert_eq!(waits.await.unwrap(), Ok(()));
    assert_eq!(stage.asked(from), 1);
    let took = resumed.elapsed();
    assert!(
        took >= limit / 2,
        "the list was not waited for anew: {took:?}"
    );
}

/// It may be over again before the devices are known. Nothing goes without the list for that reason.
#[tokio::test]
async fn a_look_that_a_short_pause_has_cut_short_is_had_again_before_anything_goes() {
    let way = Arc::new(Semaphore::new(0));
    let on_its_way = way.clone();
    let answer = move |_: &fake::Request| {
        let nobody = json!({ "device_keys": {} }).to_string();
        fake::Reply::Held(on_its_way.clone(), nobody)
    };
    let stage = Stage::new(Duration::ZERO, Box::new(answer)).await;
    let room = stage.room(SECRET);
    assert!(!room.are_members_synced());
    let places = u32::try_from(AT_ONCE).unwrap();
    let others = stage.door.0.lists.acquire_many(places).await.unwrap();
    let from = stage.requests();
    let pauses = async {
        while stage.asked(from) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stage.session.pause();
        tokio::time::sleep(Duration::from_millis(100)).await;
        stage.session.resume();
        drop(others);
        way.add_permits(5);
    };
    let goes = async { futures::join!(stage.door.before_direct(&room, LONG), pauses).0 };
    let goes = tokio::time::timeout(LONG / 2, goes).await;
    assert_eq!(goes.expect("it goes"), Ok(()));
    assert!(room.are_members_synced());
}

/// The answer is one from before the fence, so it is not kept, and nothing goes by it: the door asks
/// again.
#[tokio::test]
async fn devices_whose_answer_the_fence_has_cut_short_are_asked_for_again_before_anything_goes() {
    let (way, asked) = (Arc::new(Semaphore::new(0)), AtomicUsize::new(0));
    let on_its_way = way.clone();
    let answer = move |_: &fake::Request| {
        let nobody = json!({ "device_keys": {} }).to_string();
        match asked.fetch_add(1, Ordering::SeqCst) {
            0 => fake::Reply::Held(on_its_way.clone(), nobody),
            _ => fake::Reply::Json(nobody),
        }
    };
    let stage = Stage::new(Duration::ZERO, Box::new(answer)).await;
    let room = stage.room(SECRET);
    // (So that the list of members is not what has the door begin anew.)
    room.sync_members().await.unwrap();
    let from = stage.requests();
    let blinks = async {
        while stage.asked(from) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stage.handle.arm_write_fence();
        stage.handle.disarm_write_fence();
        way.add_permits(1);
    };
    let goes = async { futures::join!(stage.door.before_direct(&room, LONG), blinks).0 };
    let goes = tokio::time::timeout(LONG / 2, goes).await;
    assert_eq!(goes.expect("it goes"), Ok(()));
    assert_eq!(stage.asked(from), 2);
}

/// Nobody may have looked while it was shut. Other news of the session end nothing.
#[tokio::test]
async fn what_is_under_way_ends_also_when_the_door_was_shut_for_a_moment() {
    let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
    let room = stage.room(SECRET);
    let blinks = [
        (Blocked::Fenced, "the fence"),
        (Blocked::Paused, "a pause"),
        (Blocked::Paused, "a break"),
    ];
    for (why, what) in blinks {
        let mut stops = pin!(stage.door.stops());
        // (It waits for the room list.)
        let mut learns = pin!(stage.door.learn_whom_it_is_for(&room, LONG, true));
        assert_eq!(now(stops.as_mut()).await, None, "{what}");
        assert_eq!(now(learns.as_mut()).await, None, "{what}");
        stage.session.hears(Input::MembersUnsure);
        assert_eq!(now(stops.as_mut()).await, None, "{what}");
        match what {
            "the fence" => {
                stage.handle.arm_write_fence();
                stage.handle.disarm_write_fence();
            }
            "a pause" => {
                stage.session.pause();
                stage.session.resume();
            }
            _ => {
                stage.session.breaks();
                stage.session.is_mended();
            }
        }
        assert_eq!(stage.door.check_session(), Ok(()), "{what}");
        assert_eq!(now(stops).await, Some(why), "{what}");
        assert_eq!(now(learns).await, Some(Err(why)), "{what}");
    }
}

/// Whoever waits is told at once when the fence goes up: the page may be frozen a moment later.
#[tokio::test]
async fn whoever_waits_hears_that_the_fence_goes_up() {
    for paused in [false, true] {
        let stage = Stage::new(LONG, Box::new(|_| nobody_has_any())).await;
        let room = stage.room(SECRET);
        if paused {
            stage.session.pause();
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
    // (That of the start may be over by now.)
    took().await;
    assert!(took().await < half, "a second message waited again");
    for is_up in [true, false, true] {
        match is_up {
            true => stage.session.comes_back(),
            false => stage.session.hears(Input::NetworkGone),
        }
        assert!(took().await >= half, "is up: {is_up}");
        // (Both are told again and again.)
        stage.session.hears(match is_up {
            true => Input::Answered,
            false => Input::NetworkGone,
        });
        assert!(took().await < half, "is up: {is_up}, told again");
    }
    stage.session.pause();
    stage.session.resume();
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
    for is_up in [true, false, true] {
        match is_up {
            true => stage.session.comes_back(),
            false => stage.session.hears(Input::NetworkGone),
        }
        assert_eq!([asked().await, asked().await], [1, 0], "is up: {is_up}");
        stage.session.hears(match is_up {
            true => Input::Answered,
            false => Input::NetworkGone,
        });
        assert_eq!(asked().await, 0, "is up: {is_up}, told again");
    }
    stage.session.pause();
    stage.session.resume();
    assert_eq!([asked().await, asked().await], [1, 0], "after a pause");
}

/// A pause ends with a start of the sync. That is no news, and what was asked for in between holds
/// until the sync has answers.
#[tokio::test]
async fn a_pause_and_the_start_of_the_sync_after_it_are_one_outage() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    let asked = async || {
        let from = stage.requests();
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        stage.asked(from)
    };
    stage.session.comes_back();
    assert_eq!(asked().await, 1);
    stage.session.pause();
    stage.session.goes_on_and_nobody_heard_yet();
    stage.session.hears(Input::Resumed);
    assert_eq!(asked().await, 1, "after the pause");
    stage.session.hears(Input::Restarts);
    stage.session.hears(Input::Began);
    assert_eq!(asked().await, 0, "once more in the same outage");
    stage.session.hears(Input::Answered);
    assert_eq!([asked().await, asked().await], [1, 0], "after the outage");
}

/// The sync may be down for hours, and started again and again. None of these starts says that
/// anything was heard, so nobody waits for them, and nothing new is asked. The answer that ends the
/// outage does.
#[tokio::test]
async fn a_start_of_the_sync_within_an_outage_is_no_news() {
    let patience = Duration::from_millis(600);
    let stage = Stage::new(patience, Box::new(|_| nobody_has_any())).await;
    let room = stage.room(SECRET);
    let goes = async || {
        let (from, started) = (stage.requests(), Instant::now());
        assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
        let waited = started.elapsed() >= patience / 2;
        (stage.asked(from), waited)
    };
    let starts = || {
        stage.session.hears(Input::Restarts);
        stage.session.hears(Input::Began);
    };
    stage.session.comes_back();
    assert_eq!(goes().await, (1, true));
    // It fails, and is started at once.
    stage.session.hears(Input::NetworkGone);
    starts();
    assert_eq!([goes().await, goes().await], [(1, true), (0, false)]);
    for _ in 0..3 {
        starts();
        assert_eq!(goes().await, (0, false));
    }
    stage.session.hears(Input::Answered);
    assert_eq!([goes().await, goes().await], [(1, true), (0, false)]);
}

/// The gate opens before it is told what a pause means for the devices and the members. What went in
/// that moment would go by what was known before the pause.
#[tokio::test]
async fn nothing_goes_between_the_end_of_a_pause_and_what_it_means() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    stage.session.comes_back();
    assert_eq!(stage.door.before_direct(&room, LONG).await, Ok(()));
    let from = stage.requests();
    stage.session.pause();
    stage.session.goes_on_and_nobody_heard_yet();
    assert_eq!(stage.door.check_live(&room), Err(Blocked::Paused));
    let mut waits = pin!(stage.door.before_direct(&room, LONG));
    assert!(now(waits.as_mut()).await.is_none());
    assert_eq!(stage.requests(), from);
    stage.session.hears(Input::Resumed);
    assert_eq!(waits.await, Ok(()));
    assert_eq!(stage.asked(from), 1);
}

/// Whoever turns the send queues has broken down, and is there again after a moment: until then
/// nobody knows whom something is for. That is waited out like a pause.
#[tokio::test]
async fn what_goes_past_the_queues_waits_for_whoever_turns_them() {
    let stage = Stage::quick().await;
    let room = stage.room(OPEN);
    stage.session.breaks();
    assert_eq!(stage.door.check_live(&room), Err(Blocked::NotReady));
    assert_eq!(stage.door.check_begin(&room), Ok(()));
    let (mut waits, mut opens) = (
        pin!(stage.door.before_direct(&room, LONG)),
        pin!(stage.door.opens(&room)),
    );
    assert!(now(waits.as_mut()).await.is_none());
    assert!(now(opens.as_mut()).await.is_none());
    stage.session.is_mended();
    assert_eq!(waits.await, Ok(()));
    assert_eq!(now(opens).await, Some(Ok(())));

    stage.session.breaks();
    let refused = stage.door.before_direct(&room, Duration::from_millis(300));
    assert_eq!(refused.await, Err(Blocked::NotReady));
    let mut opens = pin!(stage.door.opens(&room));
    assert!(now(opens.as_mut()).await.is_none());
    stage.session.breaks_for_good();
    assert_eq!(now(opens).await, Some(Err(Blocked::Broken)));
}

/// The owner of the queues finds out that the computer slept as soon as it has something to do. What
/// goes past the queues may be the first that happens, and is nothing that the owner hears of.
#[tokio::test]
async fn the_first_message_after_a_sleep_goes_by_nothing_from_before_it() {
    for waits_for_the_list in [true, false] {
        let stage = Stage::quick().await;
        let room = stage.room(SECRET);
        stage.session.comes_back();
        let sends = async || {
            let from = stage.requests();
            let sent = if waits_for_the_list {
                stage.door.before_direct(&room, LONG).await
            } else {
                stage.door.before_fast(&room, LONG).await
            };
            assert_eq!(sent, Ok(()));
            stage.asked(from)
        };
        assert_eq!([sends().await, sends().await], [1, 0]);
        for breaks in [false, true] {
            stage.session.has_slept();
            if breaks {
                // The gate does not say so yet as whoever waits hears of it.
                stage.session.breaks_over_the_next_thing();
            }
            assert_eq!([sends().await, sends().await], [1, 0]);
        }
    }
}

/// An owner that never comes to it holds nothing for longer than the list may, and one that breaks down
/// meanwhile is waited for like any other.
#[tokio::test]
async fn an_owner_that_does_not_catch_up_holds_nothing_for_ever() {
    let stage = Stage::quick().await;
    let room = stage.room(SECRET);
    stage.session.comes_back();
    stage.session.is_stuck(true);
    let from = stage.requests();
    let limit = Duration::from_millis(300);
    assert_eq!(stage.door.before_direct(&room, limit).await, Ok(()));
    assert_eq!(stage.asked(from), 1);

    let mut waits = pin!(stage.door.before_direct(&room, LONG));
    assert!(now(waits.as_mut()).await.is_none());
    stage.session.breaks();
    assert!(now(waits.as_mut()).await.is_none());
    stage.session.is_stuck(false);
    stage.session.is_mended();
    assert_eq!(waits.await, Ok(()));

    stage.session.is_stuck(true);
    let mut waits = pin!(stage.door.before_direct(&room, LONG));
    assert!(now(waits.as_mut()).await.is_none());
    stage.session.breaks_for_good();
    assert_eq!(now(waits).await, Some(Err(Blocked::Broken)));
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
        stage.session.outbox(),
        LateMembers::new(stage.handle.fenced.clone(), Arc::new(list)),
        stage.devices.devices.clone(),
        stage.left.clone(),
    );
    stage.session.ends();
    for for_the_list in [true, false] {
        for _ in 0..30 {
            let learned = door.learn_whom_it_is_for(&room, LONG, for_the_list).await;
            assert_eq!(learned, Err(Blocked::Over));
            assert!(room.are_members_synced(), "the room was looked at");
        }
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

/// The queues ask the same server, and nobody waits for it a second time in that outage, whoever did
/// before.
#[tokio::test]
async fn a_server_that_was_silent_is_waited_for_once_in_an_outage() {
    let mut stage = Stage::new(Duration::ZERO, Box::new(|_| fake::Reply::Never)).await;
    let answer = Duration::from_millis(500);
    stage.door = Door::new(
        stage.session.outbox(),
        LateMembers::default(),
        stage.devices.devices.clone().that_waits(answer),
        stage.left.clone(),
    );
    let room = stage.room(SECRET);
    let goes = async |limit| {
        let (from, began) = (stage.requests(), Instant::now());
        assert_eq!(stage.door.before_direct(&room, limit).await, Ok(()));
        (stage.asked(from), began.elapsed())
    };
    // Who had less time than an answer may take has learned nothing about the server.
    let (asked, _) = goes(answer / 2).await;
    assert_eq!(asked, 1);
    assert_eq!(stage.session.was_told().len(), 0);
    for outage in 1..=2 {
        let (asked, took) = goes(LONG).await;
        assert!(asked == 1 && took >= answer, "{outage}: {asked}, {took:?}");
        let mut told = stage.session.was_told();
        let is_silent = |input: &Input| {
            let answer = |answer| answer == Devices::Silent;
            matches!(input, Input::Devices { answer: said, .. } if answer(*said))
        };
        assert!(told.len() == 1 && is_silent(&told[0]), "{told:?}");
        stage.session.hears(told.remove(0));
        let (asked, took) = goes(LONG).await;
        assert!(asked == 0 && took < answer, "{outage}: {asked}, {took:?}");
        stage.session.comes_back();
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
