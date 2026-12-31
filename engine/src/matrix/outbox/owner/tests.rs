//! The owner with a real client, whose server is a stand-in: when what is written goes, and that it
//! goes once and in order. The rules have tests of their own for each of their reasons. These here are
//! about what lies between the rules and the SDK.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use matrix_sdk::ruma::OwnedRoomId;
use tokio::sync::Semaphore;

use super::*;
use crate::matrix::direct::Blocked;
use crate::matrix::outbox::handle::{Keeper, Manner, NOTHING_GOES, Outbox};
use crate::matrix::outbox::stage::{Does, HERE, LONG, QUIET, ROOMS, Stage, THERE, text, until};
use crate::matrix::outbox::{Devices, Queue};
use crate::matrix::{MatrixEvent, MatrixEventRx, matrix_event_channel};

mod breaks;
mod fence;
mod news;
mod reasons;
mod returns;
mod sleeps;

/// The two clocks, which a test can move.
#[derive(Default)]
struct Clocks {
    /// How much further than the real ones they are.
    measured: Mutex<Duration>,
    on_the_wall: Mutex<Duration>,
    /// How often the owner has read them. It does so once in each turn, when it has taken what it was
    /// told, and before it does anything with that.
    turns: AtomicUsize,
    /// It is held up there for as long as this is so, and hears nothing.
    holds: AtomicBool,
    is_held: AtomicBool,
    /// It breaks down there, once.
    breaks: AtomicBool,
}

impl Clocks {
    fn read(&self) -> (Instant, SystemTime) {
        self.turns.fetch_add(1, Ordering::SeqCst);
        // (Not for ever: a test that fails meanwhile is to end.)
        let since = Instant::now();
        while self.holds.load(Ordering::SeqCst) && since.elapsed() < LONG {
            self.is_held.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
        }
        self.is_held.store(false, Ordering::SeqCst);
        if self.breaks.swap(false, Ordering::SeqCst) {
            std::panic::resume_unwind(Box::new("on purpose"));
        }
        let measured = Instant::now() + *self.measured.lock().unwrap();
        let on_the_wall = SystemTime::now() + *self.on_the_wall.lock().unwrap();
        (measured, on_the_wall)
    }
}

/// Knows the devices of everybody at once, and notes for which rooms it was asked.
#[derive(Clone, Default)]
struct People {
    looks: Arc<Looks>,
    devices: Arc<Mutex<Vec<Rooms>>>,
    members: Arc<Mutex<Vec<Members>>>,
    /// Nobody answers for the devices.
    has_no_devices: bool,
    /// What an answer about members takes, if it does not come at once.
    answers: Option<Arc<Semaphore>>,
    /// Whoever looks for members by the first number that is asked by is cut short by the fence, each
    /// when there is a permit. It is down again already. (It cuts those short who look as it goes up,
    /// and nobody who begins after that.)
    cuts: Option<Arc<Semaphore>>,
    /// How the gate was each time a look was given up.
    given_up: Arc<Mutex<Vec<Option<Shut>>>>,
    outbox: Arc<OnceLock<Outbox>>,
}

type Rooms = Vec<OwnedRoomId>;

/// A question for the members of rooms.
#[derive(Clone)]
struct Members {
    rooms: Rooms,
    number: u64,
    blind: bool,
}

/// A look that is not done yet. If it is given up, that is noted.
struct UnderWay<'a> {
    people: &'a People,
    is_done: bool,
}

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        if !self.is_done
            && let Some(outbox) = self.people.outbox.get()
        {
            if self.people.looks.lets_go_slowly.load(Ordering::SeqCst) {
                std::thread::sleep(QUIET);
            }
            let how = outbox.why_shut();
            self.people.given_up.lock().unwrap().push(how);
        }
    }
}

/// The looks at what waits in the queues.
#[derive(Default)]
struct Looks {
    all: AtomicUsize,
    /// Those of them that were for every room.
    everywhere: AtomicUsize,
    under_way: AtomicUsize,
    /// How many were under way at the same time, at most.
    at_once: AtomicUsize,
    /// None is done while this is so.
    held: AtomicBool,
    /// One that is given up takes a while until it has let go of the store.
    lets_go_slowly: AtomicBool,
}

impl Looks {
    /// How many there were, and how many of them for every room.
    fn count(&self) -> (usize, usize) {
        let count = |number: &AtomicUsize| number.load(Ordering::SeqCst);
        (count(&self.all), count(&self.everywhere))
    }
}

impl AsksForPeople for People {
    async fn queues(
        self,
        client: Client,
        rooms: Vec<OwnedRoomId>,
        everywhere: bool,
    ) -> Option<BTreeMap<OwnedRoomId, Queue>> {
        let looks = &self.looks;
        looks.all.fetch_add(1, Ordering::SeqCst);
        looks
            .everywhere
            .fetch_add(usize::from(everywhere), Ordering::SeqCst);
        let under_way = looks.under_way.fetch_add(1, Ordering::SeqCst) + 1;
        looks.at_once.fetch_max(under_way, Ordering::SeqCst);
        let mut this = UnderWay {
            people: &self,
            is_done: false,
        };
        let found = looks::what_waits(client, rooms, everywhere).await;
        until("the look may end", || !looks.held.load(Ordering::SeqCst)).await;
        looks.under_way.fetch_sub(1, Ordering::SeqCst);
        this.is_done = true;
        found
    }

    async fn devices(self, rooms: Vec<OwnedRoomId>) -> Vec<(Vec<OwnedRoomId>, Devices)> {
        self.devices.lock().unwrap().push(rooms.clone());
        if self.has_no_devices {
            std::future::pending::<()>().await;
        }
        vec![(rooms, Devices::Known)]
    }

    async fn members(
        self,
        rooms: Vec<OwnedRoomId>,
        number: u64,
        blind: bool,
    ) -> Result<(), Blocked> {
        let is_the_first_number = {
            let mut members = self.members.lock().unwrap();
            members.push(Members {
                rooms,
                number,
                blind,
            });
            members[0].number == number
        };
        if is_the_first_number && let Some(cuts) = self.cuts {
            cuts.acquire().await.unwrap().forget();
            return Err(Blocked::Fenced);
        }
        if let Some(answers) = self.answers {
            answers.acquire().await.unwrap().forget();
        }
        Ok(())
    }
}

/// A room waits for the sync for as long as any test runs, unless the test says otherwise.
const PATIENCE: Duration = Duration::from_secs(60);
const PAUSES: &[Duration] = &[Duration::from_millis(300)];
const RESTARTS: &[Duration] = &[Duration::from_millis(50); 5];

struct World {
    stage: Stage,
    keeper: Keeper,
    outbox: Outbox,
    people: People,
    clocks: Arc<Clocks>,
    /// Whether the room list is up to date.
    list: watch::Sender<bool>,
    /// How often the owner has begun to listen to that anew: as it begins, and with each sync.
    listens: Arc<AtomicUsize>,
    /// It panics whenever it does so.
    panics: Arc<AtomicBool>,
    fence: watch::Sender<bool>,
    events: MatrixEventRx,
}

impl World {
    /// The owner has not begun.
    async fn new(patience: Duration, pauses: &'static [Duration]) -> Self {
        Self::of(Stage::new().await, patience, pauses, RESTARTS).await
    }

    async fn of(
        stage: Stage,
        patience: Duration,
        pauses: &'static [Duration],
        restarts: &'static [Duration],
    ) -> Self {
        let clocks = Arc::new(Clocks::default());
        let reads = clocks.clone();
        let manner = Manner {
            restarts,
            clock: Arc::new(move || reads.read()),
            ..Manner::new(patience, pauses)
        };
        let (events, tells) = matrix_event_channel();
        let (fence, is_up) = watch::channel(false);
        let keeper = Keeper::new(stage.client.clone(), is_up, events, manner).await;
        let people = People::default();
        assert!(people.outbox.set(keeper.outbox()).is_ok());
        Self {
            stage,
            outbox: keeper.outbox(),
            keeper,
            people,
            clocks,
            list: watch::Sender::new(false),
            listens: Arc::default(),
            panics: Arc::default(),
            fence,
            events: tells,
        }
    }

    fn begin(&mut self) {
        let (list, listens) = (self.list.clone(), self.listens.clone());
        let panics = self.panics.clone();
        let lists = move || {
            listens.fetch_add(1, Ordering::SeqCst);
            if panics.load(Ordering::SeqCst) {
                // Without the words about it: to put them together may take a second, and longer
                // where other tests do so, too.
                std::panic::resume_unwind(Box::new("on purpose"));
            }
            Box::pin(says(list.subscribe()))
        };
        let client = self.stage.client.clone();
        self.keeper.begin(client, self.people.clone(), lists);
    }

    /// The sync has begun and got an answer, and the room list is up to date.
    fn sync_is_up(&self) {
        self.outbox.tell(Input::Restarts);
        self.outbox.tell(Input::Began);
        self.outbox.tell(Input::Answered);
        self.list.send_replace(true);
    }

    /// The owner has begun, and all is well.
    async fn all_is_well() -> Self {
        Self::all_is_well_with(PAUSES).await
    }

    async fn all_is_well_with(pauses: &'static [Duration]) -> Self {
        let mut world = Self::new(PATIENCE, pauses).await;
        world.begin();
        world.sync_is_up();
        world.it_knows_all().await;
        world
    }

    /// It has heard that the sync has answered, and that the room list is up to date.
    async fn it_knows_all(&self) {
        let session = self.outbox.session();
        until("it knows all", || !session.borrow().is_blind()).await;
    }

    /// Everything that waits has gone, and no room is on any more, by the gate and in the SDK.
    async fn nothing_is_on(&self) {
        let all_off = || ROOMS.iter().all(|room| !self.stage.is_on(room));
        until("every room is off again", all_off).await;
    }

    /// Nothing more goes in `room` than these, and it is off.
    async fn only_these_go(&self, room: &str, words: &[&str]) {
        self.stage.only_these_go(room, words).await;
        assert!(!self.stage.is_on(room));
    }

    /// How often the people were asked for, by devices and by members.
    fn asked(&self) -> (usize, usize) {
        let devices = self.people.devices.lock().unwrap().len();
        (devices, self.people.members.lock().unwrap().len())
    }

    fn outage(&self) -> u64 {
        self.outbox.session().borrow().outage()
    }

    /// The owner has taken in what it was told until now, and done what follows from it.
    async fn it_was_heard(&self) {
        let before = self.listens.load(Ordering::SeqCst);
        // It hears one after the other. When it is at the second it is done with the first.
        self.outbox.tell(Input::Began);
        self.outbox.tell(Input::Began);
        let heard = || self.listens.load(Ordering::SeqCst) >= before + 2;
        until("the owner has heard it", heard).await;
    }

    /// The owner stands still from now on, in the middle of a turn. It hears of nothing that comes.
    async fn stands_still(&self) {
        self.clocks.holds.store(true, Ordering::SeqCst);
        self.outbox.tell(Input::Answered);
        let is_held = || self.clocks.is_held.load(Ordering::SeqCst);
        until("the owner stands still", is_held).await;
    }

    fn goes_on(&self) {
        self.clocks.holds.store(false, Ordering::SeqCst);
    }

    /// The clock that measures goes on by this much, and the one on the wall by that much.
    fn time_goes_on(&self, measured: Duration, on_the_wall: Duration) {
        *self.clocks.measured.lock().unwrap() += measured;
        *self.clocks.on_the_wall.lock().unwrap() += on_the_wall;
    }

    fn notices(&mut self) -> Vec<String> {
        let mut all = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            match event {
                MatrixEvent::ActionFailed(notice) => all.push(notice),
                other => panic!("{other:?}"),
            }
        }
        all
    }
}

/// What the list says now, and each time it changes.
fn says(list: watch::Receiver<bool>) -> impl Stream<Item = bool> + Send {
    futures::stream::unfold((list, true), |(mut list, is_first)| async move {
        if !is_first {
            list.changed().await.ok()?;
        }
        let fresh = *list.borrow_and_update();
        Some((fresh, (list, false)))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_from_before_goes_once_its_people_are_asked_for() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    for room in [HERE, THERE] {
        world.stage.write(room, "from before").await;
    }
    world.sync_is_up();
    world.only_these_go(HERE, &[]).await;
    // What it was told before it began is still there.
    world.begin();
    for room in [HERE, THERE] {
        world.stage.only_these_go(room, &["from before"]).await;
    }
    world.nothing_is_on().await;
    assert_eq!(world.asked(), (1, 2), "one question for all devices");
    let members = world.people.members.lock().unwrap().clone();
    let is_one = |asked: &Members| asked.rooms.len() == 1 && !asked.blind;
    assert!(members.iter().all(is_one));
}

/// The list of a big room takes long.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_waits_for_the_members_of_another_room() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    let answers = Arc::new(Semaphore::new(1));
    world.people.answers = Some(answers.clone());
    for room in [HERE, THERE] {
        world.stage.write(room, "hello").await;
    }
    world.sync_is_up();
    world.begin();
    let gone = || world.stage.asked(HERE).len() + world.stage.asked(THERE).len();
    until("one of them goes", || gone() > 0).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(gone(), 1);
    answers.add_permits(1);
    until("the other one, too", || gone() == 2).await;
}

/// All of them once more, and not all for each that was cut short: every time costs whoever is there new
/// keys. The owner may hear of the last one when it has asked for all of them anew already.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_was_looked_for_as_the_fence_went_up_is_looked_for_again() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    let cuts = Arc::new(Semaphore::new(0));
    let answers = Arc::new(Semaphore::new(0));
    world.people.cuts = Some(cuts.clone());
    world.people.answers = Some(answers.clone());
    for room in [HERE, THERE] {
        world.stage.write(room, "hello").await;
    }
    world.sync_is_up();
    world.begin();
    until("both are looked for", || world.asked() == (1, 2)).await;
    cuts.add_permits(1);
    until("both are looked for again", || world.asked() == (1, 4)).await;
    // The owner hears of the other cut while both are still looked for. (If it asked for everybody a
    // third time, there are answers for that, too.)
    let turns = || world.clocks.turns.load(Ordering::SeqCst);
    let before = turns();
    cuts.add_permits(1);
    let is_heard = || cuts.available_permits() == 0 && turns() > before;
    until("it hears of the other cut", is_heard).await;
    answers.add_permits(4);
    for room in [HERE, THERE] {
        world.stage.only_these_go(room, &["hello"]).await;
    }
    world.nothing_is_on().await;
    assert_eq!(world.asked(), (1, 4));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_waits_for_the_sync_the_list_and_its_people() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    let answers = Arc::new(Semaphore::new(0));
    world.people.answers = Some(answers.clone());
    world.begin();
    world.stage.write(HERE, "hello").await;
    world.outbox.tell(Input::Began);
    world.only_these_go(HERE, &[]).await;
    world.outbox.tell(Input::Answered);
    world.only_these_go(HERE, &[]).await;
    assert_eq!(world.asked(), (0, 0));
    world.list.send_replace(true);
    until("they are asked for", || world.asked() == (1, 1)).await;
    world.only_these_go(HERE, &[]).await;
    answers.add_permits(1);
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
}

/// While all is well nobody is asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_into_a_quiet_room_goes_at_once_and_the_room_is_off_again() {
    let mut world = World::all_is_well().await;
    for (n, words) in ["one", "two", "three"].into_iter().enumerate() {
        world.stage.write(HERE, words).await;
        until("it went", || world.stage.asked(HERE).len() == n + 1).await;
        world.nothing_is_on().await;
    }
    world.only_these_go(HERE, &["one", "two", "three"]).await;
    assert_eq!(world.asked(), (1, 1));
    assert!(world.notices().is_empty());
}

/// Neither is told by the SDK (see `sdk_tests`): the store says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_what_was_on_its_way_goes_without_anybody_telling_of_it() {
    let world = World::all_is_well().await;
    let answers = world.stage.holds("first words");
    let message = world.stage.write(HERE, "first words").await;
    until("it is on its way", || world.stage.has_come("first words")).await;
    assert!(message.edit(text("better ones")).await.unwrap());
    answers.add_permits(1);
    let all = ["first words", "better ones"];
    world.stage.only_these_go(HERE, &all).await;
    world.nothing_is_on().await;
}

/// The app was paused while the first part was on its way. Nobody tells of the rest, neither then nor
/// afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn what_became_ready_in_a_pause_goes_once_it_is_over() {
    let world = World::all_is_well().await;
    let first = ["first words", "the small version"].map(|words| world.stage.holds(words));
    let message = world.stage.write(HERE, "first words").await;
    world.stage.sends_picture(THERE).await;
    let are_on_their_way =
        || world.stage.has_come("first words") && world.stage.has_come("the small version");
    until("both are on their way", are_on_their_way).await;
    assert!(message.edit(text("better ones")).await.unwrap());
    world.keeper.pause();
    for answers in first {
        answers.add_permits(1);
    }
    world.only_these_go(HERE, &["first words"]).await;
    world.only_these_go(THERE, &[]).await;
    world.keeper.resume();
    world.it_was_heard().await;
    world.outbox.tell(Input::Answered);
    let all = ["first words", "better ones"];
    world.stage.only_these_go(HERE, &all).await;
    world.stage.only_these_go(THERE, &["picture.png"]).await;
    world.nothing_is_on().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_while_the_app_is_paused_and_it_goes_on_after_an_answer() {
    let world = World::all_is_well().await;
    let answers = world.stage.holds("on its way");
    world.stage.write(HERE, "on its way").await;
    until("it is on its way", || world.stage.has_come("on its way")).await;
    world.stage.write(HERE, "behind it").await;
    world.keeper.pause();
    // At once, and not only when the owner has heard of it.
    assert!(ROOMS.iter().all(|room| !world.stage.is_on(room)));
    assert_eq!(world.outbox.why_shut(), Some(Shut::Paused));
    answers.add_permits(1);
    world.stage.write(THERE, "in another room").await;
    world.only_these_go(HERE, &["on its way"]).await;
    world.only_these_go(THERE, &[]).await;

    world.keeper.resume();
    world.only_these_go(THERE, &[]).await;
    assert_eq!(world.outbox.why_shut(), None);
    world.outbox.tell(Input::Answered);
    let all = ["on its way", "behind it"];
    world.stage.only_these_go(HERE, &all).await;
    world.stage.only_these_go(THERE, &["in another room"]).await;
    world.nothing_is_on().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn paused_again_before_it_was_heard_that_it_goes_on_it_stays_paused() {
    let world = World::all_is_well().await;
    world.keeper.resume();
    assert_eq!(world.outbox.why_shut(), None, "it was not paused");
    let (before, asked) = (world.outage(), world.asked());
    world.stands_still().await;
    for _ in 0..50 {
        world.keeper.pause();
        world.keeper.resume();
        world.keeper.pause();
    }
    world.goes_on();
    world.outbox.tell(Input::Answered);
    world.stage.write(HERE, "hello").await;
    world.only_these_go(HERE, &[]).await;
    assert_eq!(world.outbox.why_shut(), Some(Shut::Paused));
    // Nor has it begun to ask the server for anything.
    assert_eq!((world.outage(), world.asked()), (before, asked));
    world.keeper.resume();
    world.it_was_heard().await;
    assert!(world.outage() > before, "that is an outage of its own");
    world.outbox.tell(Input::Answered);
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
}

/// Whoever puts it up tells nobody but the watch.
#[tokio::test(flavor = "multi_thread")]
async fn behind_the_fence_nothing_goes_until_it_is_down() {
    let world = World::all_is_well().await;
    let answers = world.stage.holds("on its way");
    world.stage.write(HERE, "on its way").await;
    until("it is on its way", || world.stage.has_come("on its way")).await;
    world.stage.write(HERE, "behind it").await;
    world.fence.send_replace(true);
    world.nothing_is_on().await;
    answers.add_permits(1);
    world.only_these_go(HERE, &["on its way"]).await;
    world.fence.send_replace(false);
    let all = ["on its way", "behind it"];
    world.stage.only_these_go(HERE, &all).await;
    world.nothing_is_on().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_message_is_tried_again_after_its_pause_and_an_answer() {
    let world = World::all_is_well().await;
    world.stage.plan("busy", Does::Busy);
    world.stage.write(HERE, "busy").await;
    let tried = || !world.stage.asked(HERE).is_empty() && !world.stage.is_on(HERE);
    until("it failed", tried).await;
    tokio::time::sleep(QUIET).await;
    let tries = world.stage.asked(HERE).len();
    world.stage.takes_all();
    // The pause is over, but no sync has answered since.
    tokio::time::sleep(PAUSES[0]).await;
    assert_eq!(world.stage.asked(HERE).len(), tries);
    world.outbox.tell(Input::Answered);
    until("it went", || world.stage.asked(HERE).len() == tries + 1).await;
    world.nothing_is_on().await;
    world.stage.write(HERE, "the next").await;
    until("it went", || world.stage.asked(HERE).len() == tries + 2).await;
    world.nothing_is_on().await;
}

/// Somebody who comes back to the page does not want to wait for a pause of a minute.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_comes_back_has_all_that_failed_tried_at_once() {
    const LONG_PAUSES: &[Duration] = &[Duration::from_secs(600)];
    let world = World::all_is_well_with(LONG_PAUSES).await;
    world.stage.plan("busy", Does::Busy);
    for room in [HERE, THERE] {
        world.stage.write(room, "busy").await;
    }
    let tried = |room| !world.stage.asked(room).is_empty() && !world.stage.is_on(room);
    until("both failed", || tried(HERE) && tried(THERE)).await;
    tokio::time::sleep(QUIET).await;
    let tries = [HERE, THERE].map(|room| world.stage.asked(room).len());
    world.stage.takes_all();
    world.outbox.tell(Input::Answered);
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        [HERE, THERE].map(|room| world.stage.asked(room).len()),
        tries
    );
    world.outbox.try_all();
    let went = |(room, tries): (&str, usize)| world.stage.asked(room).len() == tries + 1;
    until("both went", || {
        went((HERE, tries[0])) && went((THERE, tries[1]))
    })
    .await;
    world.nothing_is_on().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_message_holds_its_room_until_it_is_thrown_away() {
    let world = World::all_is_well().await;
    world.stage.plan("refused", Does::Refuses);
    let refused = world.stage.write(HERE, "refused").await;
    world.stage.write(HERE, "behind it").await;
    world.stage.only_these_go(HERE, &["refused"]).await;
    world.nothing_is_on().await;
    refused.abort().await.unwrap();
    let all = ["refused", "behind it"];
    world.stage.only_these_go(HERE, &all).await;
    world.nothing_is_on().await;
}

/// Neither where nothing waits nor where something does, and not behind the fence.
#[tokio::test(flavor = "multi_thread")]
async fn while_nothing_happens_the_owner_sleeps() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    world.begin();
    let turns = |world: &World| world.clocks.turns.load(Ordering::SeqCst);
    tokio::time::sleep(QUIET).await;
    let before = turns(&world);
    tokio::time::sleep(QUIET).await;
    assert_eq!(turns(&world), before);
    world.stage.write(HERE, "waits for the sync").await;
    tokio::time::sleep(QUIET).await;
    let before = turns(&world);
    tokio::time::sleep(QUIET).await;
    assert_eq!(turns(&world), before);
    world.fence.send_replace(true);
    world.sync_is_up();
    world.it_knows_all().await;
    tokio::time::sleep(QUIET).await;
    let before = turns(&world);
    tokio::time::sleep(QUIET).await;
    assert_eq!(turns(&world), before);
}

/// Somebody may keep an outbox for longer than the session lasts.
#[tokio::test(flavor = "multi_thread")]
async fn once_the_session_is_over_nothing_goes_and_the_client_is_let_go() {
    for dropped in [false, true] {
        let world = World::all_is_well().await;
        let answers = world.stage.holds("on its way");
        world.stage.write(HERE, "on its way").await;
        until("it is on its way", || world.stage.has_come("on its way")).await;
        world.stage.write(HERE, "behind it").await;
        let World {
            stage,
            mut keeper,
            outbox,
            mut events,
            ..
        } = world;
        if dropped {
            drop(keeper);
        } else {
            keeper.end().await;
        }
        assert!(ROOMS.iter().all(|room| !stage.is_on(room)));
        assert_eq!(outbox.why_shut(), Some(Shut::Over));
        // (After the end that is nobody's fault, and no notice comes.)
        outbox.tell(Input::Answered);
        answers.add_permits(1);
        stage.only_these_go(HERE, &["on its way"]).await;
        assert!(events.try_recv().is_err());

        let client = stage.client.downgrade();
        drop(stage);
        until("nobody has the client", || client.get().is_none()).await;
        assert_eq!(outbox.why_shut(), Some(Shut::Over));
    }
}

/// Everything at any moment, by the dice: pauses, the fence, outages, a panic, in the middle of what
/// is written. Whatever comes, each message goes once and in its order.
#[tokio::test(flavor = "multi_thread")]
async fn whatever_happens_each_message_goes_once_and_in_order() {
    let rounds = (0..8_u64).map(|seed| tokio::spawn(one_round(seed)));
    for (seed, round) in futures::future::join_all(rounds)
        .await
        .into_iter()
        .enumerate()
    {
        assert!(round.is_ok(), "round {seed}");
    }
}

async fn one_round(seed: u64) {
    let mut dice = seed;
    let mut below = move |n: u64| {
        dice = dice.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (dice ^ (dice >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        (mixed ^ (mixed >> 27)) % n
    };
    /// It may break down as often as the dice say.
    const MANY: &[Duration] = &[Duration::from_millis(20); 120];
    let patience = Duration::from_millis(200);
    let mut world = World::of(Stage::new().await, patience, PAUSES, MANY).await;
    world.begin();
    world.sync_is_up();
    let mut written = [(HERE, Vec::new()), (THERE, Vec::new())];
    for n in 0..120 {
        match below(12) {
            0 => world.keeper.pause(),
            1 | 2 => world.keeper.resume(),
            3 => drop(world.fence.send_replace(true)),
            4 | 5 => drop(world.fence.send_replace(false)),
            6 => world.outbox.tell(Input::Restarts),
            7 => world.sync_is_up(),
            8 if n % 3 == 0 => {
                world.panics.store(true, Ordering::SeqCst);
                world.outbox.tell(Input::Began);
                tokio::time::sleep(Duration::from_millis(5)).await;
                world.panics.store(false, Ordering::SeqCst);
            }
            _ => {
                let at = usize::try_from(below(2)).unwrap();
                let (room, words) = &mut written[at];
                words.push(format!("message {n}"));
                world.stage.write(room, words.last().unwrap()).await;
            }
        }
        tokio::time::sleep(Duration::from_millis(below(12))).await;
    }
    world.fence.send_replace(false);
    world.keeper.resume();
    let is_open = || world.outbox.why_shut().is_none();
    until("the owner is there again", is_open).await;
    world.sync_is_up();
    for (room, words) in &written {
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        world.stage.only_these_go(room, &words).await;
    }
    world.nothing_is_on().await;
    assert!(world.notices().is_empty(), "it has not given up");
}
