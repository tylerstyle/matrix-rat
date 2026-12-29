//! The gate against the SDK's own switches.

use std::sync::Arc;

use super::*;
use crate::matrix::outbox::stage::{ELSEWHERE, HERE, LEFT, ROOMS, Stage, THERE};

fn id(room: &str) -> &RoomId {
    room.try_into().unwrap()
}

/// The gate of a new session, and what moves the fence.
async fn gate(stage: &Stage) -> (Gate, watch::Sender<bool>) {
    let (fence, is_up) = watch::channel(false);
    let gate = Gate::new(stage.client.clone(), is_up).await;
    gate.begin();
    (gate, fence)
}

/// These rooms are on, by the gate and in the SDK, and no others.
#[track_caller]
fn are_on(stage: &Stage, gate: &Gate, rooms: &[&str]) {
    let mut by_the_gate = gate.on();
    let mut expected: Vec<_> = rooms.iter().map(|room| id(room).to_owned()).collect();
    by_the_gate.sort();
    expected.sort();
    assert_eq!(by_the_gate, expected);
    for room in ROOMS {
        assert_eq!(stage.is_on(room), rooms.contains(&room), "{room}");
    }
}

#[tokio::test]
async fn a_room_goes_on_and_off_by_itself() {
    let stage = Stage::new().await;
    let (gate, _fence) = gate(&stage).await;
    are_on(&stage, &gate, &[]);
    assert_eq!(gate.open(id(HERE)), Opened::Yes);
    assert_eq!(gate.open(id(THERE)), Opened::Yes);
    are_on(&stage, &gate, &[HERE, THERE]);
    gate.close(id(HERE));
    are_on(&stage, &gate, &[THERE]);
    for room in ["!nobody:localhost", LEFT] {
        assert_eq!(gate.open(id(room)), Opened::NoSuchRoom);
    }
    are_on(&stage, &gate, &[THERE]);
    assert!(!stage.is_on(LEFT));
}

/// Each reason by itself, and what takes it back.
#[tokio::test]
async fn whatever_shuts_the_gate_turns_all_off_at_once_and_lets_nobody_through() {
    type Turns = fn(&Gate, &watch::Sender<bool>);
    let reasons: [(Shut, Turns, Option<Turns>); 5] = [
        (
            Shut::Paused,
            |gate, _| gate.pause(),
            Some(|gate, _| assert!(gate.resume(gate.pause_number().unwrap()))),
        ),
        (
            Shut::Fenced,
            |_, fence| {
                fence.send_replace(true);
            },
            Some(|_, fence| {
                fence.send_replace(false);
            }),
        ),
        (
            Shut::Broken,
            |gate, _| gate.breaks(),
            Some(|gate, _| gate.is_mended()),
        ),
        (
            Shut::BrokenForGood,
            |gate, _| assert!(gate.breaks_for_good()),
            None,
        ),
        (Shut::Over, |gate, _| gate.ends(), None),
    ];
    for (why, shuts, opens) in reasons {
        let stage = Stage::new().await;
        let (gate, fence) = gate(&stage).await;
        gate.open(id(HERE));
        gate.open(id(THERE));
        shuts(&gate, &fence);
        assert_eq!(gate.why_shut(), Some(why));
        if why != Shut::Fenced {
            are_on(&stage, &gate, &[]);
        }
        // The fence is up, and nobody has told the gate: it sees it with the next room, and turns off
        // those before it.
        assert_eq!(gate.open(id(HERE)), Opened::No(why));
        are_on(&stage, &gate, &[]);
        gate.is_mended();
        assert_eq!(gate.why_shut().is_none(), why == Shut::Broken);
        if let Some(opens) = opens {
            opens(&gate, &fence);
            are_on(&stage, &gate, &[]);
            assert_eq!(gate.open(id(HERE)), Opened::Yes);
            are_on(&stage, &gate, &[HERE]);
        }
    }
}

#[tokio::test]
async fn before_it_begins_nobody_is_let_through() {
    let stage = Stage::new().await;
    // As the SDK begins.
    stage.client.send_queue().set_enabled(true).await;
    assert!(ROOMS.iter().all(|room| stage.is_on(room)));
    let gate = Gate::new(stage.client.clone(), watch::channel(false).1).await;
    assert!(!stage.client.send_queue().is_enabled());
    assert_eq!(gate.open(id(HERE)), Opened::No(Shut::NotBegun));
    are_on(&stage, &gate, &[]);
    gate.begin();
    assert_eq!(gate.open(id(HERE)), Opened::Yes);
}

#[tokio::test]
async fn whoever_waits_for_the_end_hears_of_it_also_when_it_was_before() {
    let stage = Stage::new().await;
    let (gate, _fence) = gate(&stage).await;
    let mut waits = std::pin::pin!(gate.until_over());
    gate.pause();
    gate.breaks();
    assert!(futures::poll!(waits.as_mut()).is_pending());
    gate.ends();
    assert!(futures::poll!(waits.as_mut()).is_ready());
    assert!(futures::poll!(std::pin::pin!(gate.until_over())).is_ready());
}

#[tokio::test]
async fn only_the_pause_that_is_on_can_end() {
    let stage = Stage::new().await;
    let (gate, _fence) = gate(&stage).await;
    gate.pause();
    let first = gate.pause_number().unwrap();
    gate.pause();
    assert!(!gate.resume(first), "it was paused again since");
    assert_eq!(gate.why_shut(), Some(Shut::Paused));
    let second = gate.pause_number().unwrap();
    assert!(gate.resume(second));
    assert_eq!(gate.why_shut(), None);
    assert!(!gate.resume(second), "it is over already");
}

/// Two threads, many times: whichever comes first, nothing is on once the pause is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_in_the_middle_of_a_switch_leaves_nothing_on() {
    let stage = Stage::new().await;
    let (gate, _fence) = gate(&stage).await;
    let gate = Arc::new(gate);
    let runtime = tokio::runtime::Handle::current();
    let mut let_through = 0;
    for _ in 0..300 {
        let both = Arc::new(std::sync::Barrier::new(2));
        let opens = std::thread::spawn({
            let (gate, both, runtime) = (gate.clone(), both.clone(), runtime.clone());
            move || {
                // (The SDK begins its work in a room there.)
                let _in = runtime.enter();
                both.wait();
                let opened = ROOMS.map(|room| gate.open(id(room)));
                opened
                    .iter()
                    .filter(|opened| **opened == Opened::Yes)
                    .count()
            }
        });
        both.wait();
        gate.pause();
        let off_at_once = gate.on().is_empty();
        let_through += opens.join().unwrap();
        assert!(off_at_once);
        are_on(&stage, &gate, &[]);
        assert!(gate.resume(gate.pause_number().unwrap()));
    }
    println!("{let_through} rooms were on for a moment, of 1500");
}

/// The SDK turns a room off by itself when a message fails.
#[tokio::test]
async fn it_shows_which_rooms_the_sdk_has_turned_off() {
    let stage = Stage::new().await;
    let (gate, _fence) = gate(&stage).await;
    gate.open(id(HERE));
    gate.open(id(THERE));
    let both = || [HERE, THERE].map(|room| id(room).to_owned()).to_vec();
    assert!(gate.went_off(both()).is_empty());
    stage.switch(HERE, false);
    assert_eq!(gate.went_off(both()), [id(HERE).to_owned()]);
    // One that the owner has on, and the gate has not, is off.
    let other = vec![id(ELSEWHERE).to_owned()];
    assert_eq!(gate.went_off(other.clone()), other);
    // Nobody has to know that to turn it on again.
    assert_eq!(gate.open(id(HERE)), Opened::Yes);
    are_on(&stage, &gate, &[HERE, THERE]);
    // While the gate is shut nobody has to look for it.
    gate.pause();
    assert!(gate.went_off(both()).is_empty());
}
