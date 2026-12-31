//! The fence can move at any moment, and nobody tells the owner of it: up in the middle of a turn, or
//! down again before anybody looked.
//!
//! In the first two tests the owner takes a turn only when the test says so, and its gate has a fence
//! of its own. What the gate sees and the owner does not is what moved in the middle of a turn.

use futures::stream::BoxStream;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::matrix::late_devices::ANSWER;

type Lists = fn() -> BoxStream<'static, bool>;

/// It is up to date, and stays so.
fn list() -> BoxStream<'static, bool> {
    Box::pin(futures::stream::once(async { true }).chain(futures::stream::pending()))
}

struct ByHand {
    owner: Owner<People, Lists>,
    /// The fence as the owner sees it, and as the gate does.
    fence: watch::Sender<bool>,
    at_the_gate: watch::Sender<bool>,
    told: UnboundedReceiver<Told>,
}

impl ByHand {
    /// The sync is up. The owner has not taken a turn.
    async fn new(stage: &Stage) -> Self {
        let (fence, is_up) = watch::channel(false);
        let (at_the_gate, sees) = watch::channel(false);
        let gate = Gate::new(stage.client.clone(), sees).await;
        gate.begin();
        let (tells, told) = unbounded_channel();
        for input in [Input::Restarts, Input::Began, Input::Answered] {
            assert!(tells.send(Told::Input(input)).is_ok());
        }
        let owner = Owner {
            client: stage.client.clone(),
            gate: Arc::new(gate),
            people: People::default(),
            lists: list as Lists,
            fence: is_up,
            session: watch::Sender::new(Session::new(Instant::now(), PATIENCE)),
            reasons: watch::Sender::default(),
            timer: Timer::default(),
            clock: Arc::new(|| (Instant::now(), SystemTime::now())),
            patience: PATIENCE,
            pauses: PAUSES,
            restarts: RESTARTS,
        };
        Self {
            owner,
            fence,
            at_the_gate,
            told,
        }
    }
}

/// The owner takes its turns until this is so.
async fn turns_until(
    run: &mut Run<'_, People, Lists, BoxStream<'static, bool>>,
    told: &mut UnboundedReceiver<Told>,
    what: &str,
    ready: impl Fn() -> bool,
) {
    let begins = Instant::now();
    while !ready() {
        assert!(begins.elapsed() < LONG, "it did not come to this: {what}");
        let next = tokio::time::timeout(Duration::from_millis(5), run.hears(told));
        if let Ok(heard) = next.await {
            assert!(run.turn(heard).is_none());
        }
    }
}

/// The gate turns everything off as it lets the next room not through. It is down again before the
/// owner looks.
#[tokio::test(flavor = "multi_thread")]
async fn a_blink_in_the_middle_of_a_turn_leaves_no_room_behind() {
    let stage = Stage::new().await;
    let ByHand {
        mut owner,
        fence,
        at_the_gate,
        mut told,
    } = ByHand::new(&stage).await;
    // The members of the second room are only known when the test says so.
    let known = Arc::new(Semaphore::new(1));
    owner.people.answers = Some(known.clone());
    let mut helpers = JoinSet::new();
    let (run, told) = (&mut Run::new(&owner, &mut helpers), &mut told);
    let answers = stage.holds("on its way");
    stage.write(HERE, "on its way").await;
    turns_until(run, told, "one is on", || stage.has_come("on its way")).await;
    stage.write(THERE, "hello").await;
    let are_looked_at = || owner.people.members.lock().unwrap().len() == 2;
    turns_until(run, told, "its members are looked at", are_looked_at).await;
    assert!(stage.is_on(HERE) && !stage.is_on(THERE));
    // As the owner hears of them, the room is to go on.
    at_the_gate.send_replace(true);
    known.add_permits(1);
    turns_until(run, told, "all is off", || !stage.is_on(HERE)).await;
    assert!(stage.asked(THERE).is_empty());

    at_the_gate.send_replace(false);
    fence.send_replace(true);
    fence.send_replace(false);
    let are_on = || stage.is_on(HERE) && stage.has_come("hello");
    turns_until(run, told, "both are on again", are_on).await;
    answers.add_permits(1);
    let all_off = || ROOMS.iter().all(|room| !stage.is_on(room));
    turns_until(run, told, "every room is off again", all_off).await;
    stage.only_these_go(HERE, &["on its way"]).await;
    stage.only_these_go(THERE, &["hello"]).await;
}

/// Down again after the last turn, and before the owner waits for what comes next.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_fence_does_between_a_turn_and_the_waiting_is_heard() {
    let stage = Stage::new().await;
    let ByHand {
        owner,
        fence,
        at_the_gate,
        mut told,
    } = ByHand::new(&stage).await;
    let mut helpers = JoinSet::new();
    let (run, told) = (&mut Run::new(&owner, &mut helpers), &mut told);
    let _answers = stage.holds("on its way");
    stage.write(HERE, "on its way").await;
    turns_until(run, told, "it is on", || stage.has_come("on its way")).await;
    for is_up in [true, false] {
        at_the_gate.send_replace(is_up);
        fence.send_replace(is_up);
        let heard = tokio::time::timeout(LONG, run.hears(told)).await.unwrap();
        assert!(matches!(heard, Heard::Fence), "up: {is_up}");
        assert!(run.turn(heard).is_none());
        assert_eq!(stage.is_on(HERE), !is_up);
    }
}

/// Up and down before the owner looks, as it waits or has just heard of something else. That is an end
/// for what was on, as after any other time behind the fence: in an outage the room waits anew.
#[tokio::test]
async fn a_blink_between_two_turns_leaves_no_room_on() {
    let stage = Stage::new().await;
    let ByHand {
        mut owner,
        fence,
        at_the_gate,
        mut told,
    } = ByHand::new(&stage).await;
    owner.patience = Duration::from_millis(50);
    let mut helpers = JoinSet::new();
    let (run, told) = (&mut Run::new(&owner, &mut helpers), &mut told);
    let _answers = stage.holds("on its way");
    while let Ok(before) = told.try_recv() {
        assert!(run.turn(Heard::Told(before)).is_none());
    }
    let gone = Told::Input(Input::NetworkGone);
    assert!(run.turn(Heard::Told(gone)).is_none());
    stage.write(HERE, "on its way").await;
    for is_heard in [true, false] {
        turns_until(run, told, "it is on", || stage.is_on(HERE)).await;
        for is_up in [true, false] {
            at_the_gate.send_replace(is_up);
            fence.send_replace(is_up);
        }
        let heard = if is_heard {
            run.hears(told).await
        } else {
            Heard::Time(None)
        };
        assert_eq!(matches!(heard, Heard::Fence), is_heard);
        assert!(run.turn(heard).is_none());
        assert!(!stage.is_on(HERE), "heard: {is_heard}");
    }
}

/// The time of a question for devices runs out while the page is frozen, and the owner hears of something
/// else before it hears of the fence. That nobody has answered is no fault of the server then.
#[tokio::test]
async fn a_question_that_was_under_way_as_the_fence_went_up_is_no_silence() {
    for (moves, still_waits) in [
        (&[][..], false),
        (&[true][..], true),
        (&[true, false][..], true),
    ] {
        let stage = Stage::new().await;
        let ByHand {
            mut owner,
            fence,
            at_the_gate: _at_the_gate,
            mut told,
        } = ByHand::new(&stage).await;
        let clocks = Arc::new(Clocks::default());
        let reads = clocks.clone();
        owner.clock = Arc::new(move || reads.read());
        owner.people.has_no_devices = true;
        let mut helpers = JoinSet::new();
        let (run, told) = (&mut Run::new(&owner, &mut helpers), &mut told);
        stage.write(HERE, "hello").await;
        let are_asked_for = || !owner.people.devices.lock().unwrap().is_empty();
        turns_until(run, told, "the devices are asked for", are_asked_for).await;
        assert!(run.rules.session().waits_for_devices());
        for clock in [&clocks.measured, &clocks.on_the_wall] {
            *clock.lock().unwrap() += ANSWER;
        }
        for is_up in moves {
            fence.send_replace(*is_up);
        }
        let other = Heard::Told(Told::Input(Input::Answered));
        assert!(run.turn(other).is_none());
        let waits = run.rules.session().waits_for_devices();
        assert_eq!(waits, still_waits, "the fence: {moves:?}");
    }
}

/// Up and down all the time, from another thread, while messages are written.
#[tokio::test(flavor = "multi_thread")]
async fn however_often_the_fence_moves_each_message_goes_once_and_in_order() {
    let world = World::all_is_well().await;
    let is_over = Arc::new(AtomicBool::new(false));
    let blinks = std::thread::spawn({
        let (fence, is_over) = (world.fence.clone(), is_over.clone());
        move || {
            while !is_over.load(Ordering::SeqCst) {
                fence.send_replace(true);
                fence.send_replace(false);
                std::thread::sleep(Duration::from_micros(50));
            }
        }
    });
    let words: Vec<String> = (0..60).map(|n| format!("message {n}")).collect();
    for words in &words {
        for room in ROOMS {
            world.stage.write(room, words).await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    is_over.store(true, Ordering::SeqCst);
    blinks.join().unwrap();
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    for room in ROOMS {
        world.stage.only_these_go(room, &words).await;
    }
    world.nothing_is_on().await;
}
