//! The owner of the switches: the task that hears what happens, and turns them by the rules.
//!
//! It goes from one turn to the next. A turn begins with one thing that happened ([`Heard`]): somebody
//! told of it, the SDK did, something that was looked up is there, or time has passed. The rules take
//! it in, and then say which rooms go on or off and what is to be looked up. Nothing in a turn waits
//! for anything. What takes time ([`looks`]) is done in tasks beside it.
//!
//! # When it breaks down
//!
//! A panic must neither leave a room on that should be off nor let the messages wait for ever. So the
//! gate is shut first of all. After a moment the owner begins anew, with rules that know nothing: like
//! at the start of a session, all rooms are looked at, and their people asked for. What was told
//! meanwhile waits for it. What broke it is lost, but not what it was about: what was written lies in
//! the store, and the gate knows of a pause and of the end. If that comes again and again the owner
//! gives up, and the gate stays shut ([`Ended::Broken`]).
//!
//! # A computer that slept
//!
//! Nobody tells of that, and until a sync has answered nobody knows of it. A message that is written
//! right after it would go to the devices that were known before. So each turn begins with a look at
//! the clocks ([`Nap`]). What goes past the queues begins no turn by itself, so whoever sends that has
//! the owner catch up first ([`Told::CatchUp`]).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::stream::{Fuse, Stream, StreamExt as _};
use matrix_sdk::send_queue::{RoomSendQueueUpdate, SendQueueUpdate};
use matrix_sdk::{Client, SendOutsideWasm, SyncOutsideWasm};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{oneshot, watch};

use super::gate::{Gate, Opened, Shut};
use super::looks::{self, AsksForPeople};
use super::reasons::{Reasons, tell_of_the_rooms};
use super::rules::Rules;
use super::rules::session::Session;
use super::{Input, Question};
use crate::crash::catch_unwind_future;
use crate::matrix::sync_retry;
use crate::reply_guard::TASK_STEADY_RESET;
use crate::rt::{self, JoinError, JoinSet};
use crate::time::{Instant, SystemTime};

/// What somebody told the owner.
pub(super) enum Told {
    Input(Input),
    /// The pause with this number is over.
    Resumed(u64),
    /// A timer of the session loop was due at this moment, and came long after it.
    Overdue(Instant),
    /// The user is back, and wants to see it go on: what has failed is tried now, in every room.
    TryAll,
    /// Somebody waits until this turn has told what is known of the session.
    CatchUp(oneshot::Sender<()>),
}

/// The time, by the clock that measures and by the one on the wall.
pub(super) type Clock = Arc<dyn Fn() -> (Instant, SystemTime) + Send + Sync>;

/// When the next timer of the session loop is due, if it has one (see [`Nap`]).
pub(super) type Timer = Arc<Mutex<Option<Instant>>>;

pub(super) struct Owner<People, Lists> {
    pub(super) client: Client,
    pub(super) gate: Arc<Gate>,
    pub(super) people: People,
    /// Whether the room list is up to date: now, and each time that changes.
    pub(super) lists: Lists,
    pub(super) fence: watch::Receiver<bool>,
    /// What is known of the session, for whoever sends something past the queues.
    pub(super) session: watch::Sender<Session>,
    /// Why something waits in the rooms, for whoever shows them.
    pub(super) reasons: watch::Sender<Reasons>,
    pub(super) timer: Timer,
    pub(super) clock: Clock,
    pub(super) patience: Duration,
    /// How long a room waits after a failure.
    pub(super) pauses: &'static [Duration],
    /// How long the owner waits before it begins anew, by how often it has broken down.
    pub(super) restarts: &'static [Duration],
}

/// How the owner's work ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// The session is over.
    Over,
    /// It has broken down, and does not come back.
    Broken,
}

impl<People, Lists, List> Owner<People, Lists>
where
    People: AsksForPeople,
    Lists: Fn() -> List + SendOutsideWasm + SyncOutsideWasm,
    List: Stream<Item = bool> + Unpin + SendOutsideWasm,
{
    /// Turns the switches until the session is over. Whatever is `told` stays in there while the owner
    /// is broken.
    pub(super) async fn run(self, mut told: UnboundedReceiver<Told>) -> Ended {
        let mut helpers = JoinSet::new();
        let mut restarts = 0;
        loop {
            let began = (self.clock)().0;
            let ended = catch_unwind_future(self.turns(&mut told, &mut helpers)).await;
            let is_over = matches!(ended, Ok(Ended::Over));
            if !is_over {
                // Before anything else.
                self.gate.breaks();
                // Why something waits is known to nobody until the next owner has looked, if one comes.
                self.reasons.send_replace(Reasons::default());
            }
            // They have the store in their hands, and nobody is left who wants to know. Whoever ends the
            // session waits for this, also if the owner has just broken down.
            helpers.shutdown().await;
            if is_over || self.gate.is_over() {
                return Ended::Over;
            }
            let steady = (self.clock)().0.saturating_duration_since(began);
            if steady >= TASK_STEADY_RESET {
                restarts = 0;
            }
            let Some(pause) = self.restarts.get(restarts) else {
                tracing::error!("the owner of the send queues has broken down for good");
                return Ended::Broken;
            };
            restarts += 1;
            tracing::warn!(restarts, "the owner of the send queues has broken down");
            if rt::timeout(*pause, self.gate.until_over()).await.is_ok() {
                return Ended::Over;
            }
        }
    }

    async fn turns(
        &self,
        told: &mut UnboundedReceiver<Told>,
        helpers: &mut JoinSet<Answers>,
    ) -> Ended {
        let mut run = Run::new(self, helpers);
        // What the rules before these had heard. (If the word that it is over is still to come, the
        // gate knows of the pause until then.)
        if self.gate.pause_number().is_some() {
            run.rules.hear(Input::Paused, run.now);
        }
        // Whoever is let through has to find what these rules know, which is nothing, and not what was
        // known before.
        tell_of_the_session(&self.session, &run.rules);
        self.gate.begin();
        self.gate.is_mended();
        let mut heard = Heard::Time(None);
        loop {
            if let Some(ended) = run.turn(heard) {
                return ended;
            }
            heard = run.hears(told).await;
        }
    }
}

/// What a look has found, with the number of its question.
type Answers = (u64, Vec<Input>);

/// What a turn begins with.
enum Heard {
    /// This moment has come (`None`: the first turn).
    Time(Option<Instant>),
    /// The fence went up or came down, or both.
    Fence,
    Told(Told),
    /// The SDK, about a queue.
    News(Result<SendQueueUpdate, RecvError>),
    /// Whether the room list is up to date.
    List(bool),
    /// What was looked up.
    Answers(Result<Answers, JoinError>),
}

/// The owner from its beginning to where it breaks down or the session is over.
struct Run<'a, People, Lists, List> {
    owner: &'a Owner<People, Lists>,
    rules: Rules,
    news: broadcast::Receiver<SendQueueUpdate>,
    list: Fuse<List>,
    /// What this has seen of the fence is what the last turn went by. Whatever the fence did since
    /// then begins the next one, also if it is as before again.
    fence: watch::Receiver<bool>,
    /// Whether the last turn took the fence to be up.
    fenced: bool,
    helpers: &'a mut JoinSet<Answers>,
    /// Whoever waits for this turn ([`Told::CatchUp`]).
    waits: Option<oneshot::Sender<()>>,
    /// The time of the last turn.
    now: Instant,
    nap: Nap,
    pace: Pace,
}

impl<'a, People, Lists, List> Run<'a, People, Lists, List>
where
    People: AsksForPeople,
    Lists: Fn() -> List,
    List: Stream<Item = bool> + Unpin,
{
    fn new(owner: &'a Owner<People, Lists>, helpers: &'a mut JoinSet<Answers>) -> Self {
        let (now, wall) = (owner.clock)();
        let mut rules = Rules::new(now, owner.patience, owner.pauses);
        rules.count_on_from(&owner.session.borrow());
        Self {
            owner,
            rules,
            // Before the first look, so that nothing is missed between the two.
            news: owner.client.send_queue().subscribe(),
            list: (owner.lists)().fuse(),
            fence: owner.fence.clone(),
            fenced: false,
            helpers,
            waits: None,
            now,
            nap: Nap::new(now, wall),
            pace: Pace::new(now),
        }
    }

    /// Waits for the next thing that happens. The news of the queues come before what others tell, so
    /// that a failure is heard before the answer of the sync that came after it.
    async fn hears(&mut self, told: &mut UnboundedReceiver<Told>) -> Heard {
        let next = self.pace.slows(self.rules.next(self.now, self.fenced));
        tokio::select! {
            biased;
            () = moves(&mut self.fence) => Heard::Fence,
            news = self.news.recv() => Heard::News(news),
            Some(told) = told.recv() => Heard::Told(told),
            Some(fresh) = self.list.next() => Heard::List(fresh),
            Some(answers) = self.helpers.join_next() => Heard::Answers(answers),
            () = rt::until(next) => Heard::Time(next),
        }
    }

    /// Takes in what was `heard`, and does what follows from it.
    fn turn(&mut self, heard: Heard) -> Option<Ended> {
        let (now, wall) = (self.owner.clock)();
        let mut now = now.max(self.now);
        if let Heard::Time(Some(at)) = heard {
            // A timer may come a little early (the browser's to the millisecond). What it came for is
            // due all the same.
            now = now.max(at);
        }
        self.now = now;
        self.pace.turns(now, matches!(heard, Heard::Time(_)));
        let fence_moved = matches!(heard, Heard::Fence);
        // (After the look at the clock: if it did not go up until here, it had not at that time either.)
        if fence_moved || self.fence_went_up() {
            self.rules.fence_went_up();
        }
        // Before what was heard: it is of the time after the sleep.
        let overdue = if let Heard::Told(Told::Overdue(due)) = &heard {
            Some(*due)
        } else {
            None
        };
        if self.has_slept(wall, overdue) {
            self.rules.hear(Input::Slept, now);
        }
        match heard {
            Heard::Time(_) | Heard::Fence => {}
            Heard::Told(told) => self.takes_in(told),
            Heard::News(Ok(news)) => {
                if let Some(input) = input_of(news) {
                    self.rules.hear(input, now);
                }
            }
            Heard::News(Err(RecvError::Lagged(_))) => self.rules.hear(Input::NewsLost, now),
            Heard::List(fresh) => self.rules.hear(Input::List(fresh), now),
            Heard::Answers(Ok((number, answers))) => {
                for mut answer in answers {
                    // The fence cuts all looks at the members short at once, and the first that says so
                    // has everybody looked for again.
                    let is_old = number < self.rules.session().list_no();
                    if is_old && matches!(answer, Input::MembersUnsure) {
                        continue;
                    }
                    if let Input::Waiting { still, .. } = &mut answer {
                        *still = self.owner.gate.went_off(std::mem::take(still));
                    }
                    self.rules.hear(answer, now);
                }
            }
            // The client is in our hands, and a look has an answer also when it panics: neither can
            // be. If it is so all the same, nobody would ever hear of a message again.
            Heard::News(Err(RecvError::Closed)) | Heard::Answers(Err(_)) => {
                return Some(Ended::Broken);
            }
        }
        self.turns_switches(fence_moved);
        // Before anybody is asked by one of its numbers: if the owner breaks down after that, the next
        // one must know them.
        tell_of_the_session(&self.owner.session, &self.rules);
        tell_of_the_rooms(&self.owner.reasons, &self.rules, now, self.fenced);
        if let Some(waits) = self.waits.take() {
            let _ = waits.send(());
        }
        // Whoever has shut the gate since tells of it, and that is heard next. Nobody is to be asked
        // for a message that cannot go.
        if self.owner.gate.why_shut().is_none() {
            for question in self.rules.questions(now, self.fenced) {
                self.asks(question);
            }
        }
        self.rules.session().is_over().then_some(Ended::Over)
    }

    /// Whether the computer slept since the last turn. `overdue`: a timer that the loop has seen come
    /// too late. (It may have set the next one meanwhile.)
    fn has_slept(&mut self, wall: SystemTime, overdue: Option<Instant>) -> bool {
        let gate = &self.owner.gate;
        if self.fenced || gate.is_fenced() || gate.pause_number().is_some() {
            // The session loop waits for nothing then. It may not have come to taking its timer back.
            self.nap.forgets_the_timers_until(self.now);
        }
        let timer = self.owner.timer.lock();
        let timer = *timer.unwrap_or_else(PoisonError::into_inner);
        self.nap.is_over(self.now, wall, overdue.or(timer))
    }

    fn takes_in(&mut self, told: Told) {
        match told {
            Told::Input(input) => {
                let began = matches!(input, Input::Began);
                self.rules.hear(input, self.now);
                if began {
                    // What the list has said until now was about the sync before. If it is up to date
                    // already, it says so once more.
                    self.list = (self.owner.lists)().fuse();
                }
            }
            // (Seen to at the beginning of the turn.)
            Told::Overdue(_) => {}
            // (Answered at its end.)
            Told::CatchUp(waits) => self.waits = Some(waits),
            Told::Resumed(number) => {
                if self.owner.gate.resume(number) {
                    self.rules.hear(Input::Resumed, self.now);
                }
            }
            Told::TryAll => {
                for room in self.rules.rooms_that_failed() {
                    self.rules.hear(Input::TryAgain(room), self.now);
                }
            }
        }
    }

    /// Switches the rooms on and off by the rules. `fence_moved`: that is why it is the owner's turn.
    fn turns_switches(&mut self, fence_moved: bool) {
        // (Or it did since then.)
        let fence_moved = fence_moved || self.fence.has_changed().unwrap_or(false);
        // The fence as it is now holds for the whole turn. What it does from here on is seen by the
        // gate at once, and begins the next turn.
        let is_up = *self.fence.borrow_and_update();
        let is_up = is_up || crate::matrix::is_browser_write_fenced_any();
        if fence_moved && !is_up && !self.fenced {
            // Up and down since the last turn. No room stays on for that: what was known for it is from
            // before.
            self.fenced = true;
            self.turns_them();
        }
        self.fenced = is_up;
        if self.turns_them() == Some(Shut::Fenced) {
            // It went up in the middle of this. The gate has turned everything off, also what was on
            // before, and the rules have to know that. Whether it is down again already does not
            // matter: then the rooms go on in the next turn.
            self.fenced = true;
            self.turns_them();
        }
    }

    /// Whether the fence is up, or was since the last turn. (That it was seen is not noted.)
    fn fence_went_up(&self) -> bool {
        let is_up = *self.fence.borrow() || crate::matrix::is_browser_write_fenced_any();
        is_up || self.fence.has_changed().unwrap_or(false)
    }

    /// Says why the gate let a room not through. The rest is not tried then.
    fn turns_them(&mut self) -> Option<Shut> {
        let gate = &self.owner.gate;
        let mut shut = None;
        for (room, goes_on) in self.rules.switches(self.now, self.fenced) {
            if !goes_on {
                gate.close(&room);
                continue;
            }
            let opened = match shut {
                Some(why) => Opened::No(why),
                None => gate.open(&room),
            };
            match opened {
                Opened::Yes => {}
                Opened::No(why) => {
                    self.rules.skipped(&room);
                    shut = Some(why);
                }
                Opened::NoSuchRoom => {
                    self.rules.skipped(&room);
                    self.rules.hear(Input::Left(room), self.now);
                }
            }
        }
        shut
    }

    fn asks(&mut self, question: Question) {
        let owner = self.owner;
        for question in question.apart() {
            let number = question.number();
            let answer = looks::answer(question, owner.client.clone(), owner.people.clone());
            self.helpers.spawn(async move { (number, answer.await) });
        }
    }
}

/// Has everybody see what the `rules` know of the session, if that is new.
pub(super) fn tell_of_the_session(all: &watch::Sender<Session>, rules: &Rules) {
    all.send_if_modified(|told| {
        let is_new = told != rules.session();
        if is_new {
            told.clone_from(rules.session());
        }
        is_new
    });
}

/// Ends when `what` has changed since it was last looked at.
pub(super) async fn moves<T>(what: &mut watch::Receiver<T>) {
    if what.changed().await.is_err() {
        // Nobody is left who could change it.
        std::future::pending::<()>().await;
    }
}

/// What the SDK tells of a queue. (Without a wildcard: something new there has to be looked at.)
fn input_of(news: SendQueueUpdate) -> Option<Input> {
    let room = news.room_id;
    Some(match news.update {
        RoomSendQueueUpdate::NewLocalEvent(_) => Input::Wrote(room),
        RoomSendQueueUpdate::CancelledLocalEvent { .. }
        | RoomSendQueueUpdate::ReplacedLocalEvent { .. }
        | RoomSendQueueUpdate::RetryEvent { .. }
        | RoomSendQueueUpdate::SentEvent { .. } => Input::Changed(room),
        RoomSendQueueUpdate::SendError {
            is_recoverable: true,
            ..
        } => Input::Failed(room),
        RoomSendQueueUpdate::SendError { .. } => Input::Refused(room),
        RoomSendQueueUpdate::MediaUpload { .. } => return None,
    })
}

/// How far the two clocks may be apart between two turns before that is a sleep, and not somebody who
/// sets the clock right.
const APART: Duration = Duration::from_secs(5);

/// Finds out that the computer slept, in one of two ways.
///
/// On Linux the clock that measures stands still in a sleep, and the one on the wall goes on. On
/// Windows and in some browsers both go on, but no timer comes meanwhile: then the next one of the
/// session loop is overdue. The loop sees that for itself and tells of it. But a message may be here
/// before it has come to that.
struct Nap {
    /// Both clocks at the last turn.
    at: Instant,
    wall: SystemTime,
    /// When a sleep was last seen, or the loop had no timer. One from before that says nothing new.
    seen: Option<Instant>,
}

impl Nap {
    fn new(at: Instant, wall: SystemTime) -> Self {
        Self {
            at,
            wall,
            seen: None,
        }
    }

    /// What was to come before `now` was held up by something else than a sleep.
    fn forgets_the_timers_until(&mut self, now: Instant) {
        self.seen = Some(now);
    }

    /// Whether the computer slept since the last turn. `timer`: when the session loop is to wake next.
    fn is_over(&mut self, now: Instant, wall: SystemTime, timer: Option<Instant>) -> bool {
        let measured = now.saturating_duration_since(self.at);
        let on_the_wall = wall.duration_since(self.wall).unwrap_or_default();
        let timer = timer.filter(|due| self.seen.is_none_or(|seen| *due > seen));
        let is_overdue = timer.is_some_and(|due| sync_retry::slept(due, now));
        (self.at, self.wall) = (now, wall);
        let slept = is_overdue || on_the_wall > measured + APART;
        if slept {
            self.seen = Some(now);
        }
        slept
    }
}

/// So close together the clock alone may wake the owner a few times. More than that is a mistake.
const CLOSE: Duration = Duration::from_millis(50);
/// How often in a row.
const ROW: u32 = 20;

/// Keeps a mistake in when the rules want to be asked again from using up a processor.
struct Pace {
    last: Instant,
    /// How many turns in a row were close together, with nothing heard but the time.
    row: u32,
}

impl Pace {
    fn new(now: Instant) -> Self {
        Self { last: now, row: 0 }
    }

    fn turns(&mut self, now: Instant, by_the_clock: bool) {
        // (Also those that are slowed down already.)
        let is_close = by_the_clock && now < self.last + 2 * CLOSE;
        self.row = if is_close {
            self.row.saturating_add(1)
        } else {
            0
        };
        self.last = now;
        if self.row == ROW {
            tracing::warn!("the owner of the send queues wakes again and again");
        }
    }

    fn slows(&self, next: Option<Instant>) -> Option<Instant> {
        let earliest = (self.row >= ROW).then(|| self.last + CLOSE);
        next.max(next.and(earliest))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
