//! What is written in a room goes into its send queue in the order it was written in: each room
//! has a lane, and in a lane one piece comes after the other. A room that has to wait (for a
//! message that is answered, for its store) holds back no other.
//!
//! A piece first makes itself ready ([`Turn::ready`]), and then hands what it has to the send
//! queue ([`Turn::write`]). Up to that moment it can be given up, and at the end of the session
//! it is: nothing was sent then, and it says so. From then on it cannot. The store may have the
//! message although nobody waits for it any more, and the message would go out at the next start,
//! while its text is back in the composer. So what is being written is waited for a moment
//! ([`Limits::stop`]), and what takes longer is answered with what is true: that it is not known
//! whether it was sent.
//!
//! Each piece owes an answer from the moment it is in its lane ([`Answer`]), and gives one
//! whatever becomes of it. Nothing here is aborted from outside: a piece ends by itself when the
//! session does, also where nobody can wait for it (a worker that crashes).
//!
//! The user may take out what waits: a file, or a big upload whose message waits here. Then it
//! is gone from its lane at once ([`Lanes::take_out`]), and nothing waits for it.
//!
//! Here is the order. What a piece may do in its turn is in [`turn`], what it says in the end in
//! [`answer`], and what the user is told while it waits in [`shown`].

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::{BoxFuture, SendOutsideWasm};
use tokio::sync::{Notify, watch};

use super::late_members::LateMembers;
use super::left::LeftRooms;
use super::outbox::Outbox;
use crate::locks::lock_or_recover;
use crate::rt;
use crate::time::Instant;

mod answer;
mod shown;
#[cfg(test)]
mod tests;
mod turn;

pub(super) use answer::{Answer, Why};
pub use shown::{Step, Waiting};
pub(super) use turn::Turn;

/// How much longer than [`Limits::stop`] the end of a session waits for the lanes: a piece ends
/// by itself then, and only has to be let.
const STOP_SPARE: Duration = Duration::from_millis(500);

/// How long, and how much. In one place, so that the tests need not wait as long.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// How long a write that has begun may go on after the session has stopped.
    pub(super) stop: Duration,
    /// How long the server has to send the message that something belongs to: the one that is
    /// answered, or changed.
    pub(super) original: Duration,
    /// How long a file may stand still while it is read. (For the four that are read at once, in
    /// all rooms together: one that waits for its turn there has no limit of its own. The browser
    /// has its files in memory, and does all work with them in one go.)
    #[cfg(not(target_family = "wasm"))]
    pub(super) reading: Duration,
    /// How long a file may take to be made ready once it is read.
    #[cfg(not(target_family = "wasm"))]
    pub(super) decoding: Duration,
    /// How many pieces wait in one room at most.
    pub(super) pieces: usize,
    /// How long something waits before the user is told.
    pub(super) moment: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            stop: Duration::from_secs(2),
            original: Duration::from_secs(10),
            #[cfg(not(target_family = "wasm"))]
            reading: Duration::from_secs(15),
            #[cfg(not(target_family = "wasm"))]
            decoding: Duration::from_secs(30),
            pieces: 100,
            moment: Duration::from_secs(1),
        }
    }
}

/// The lanes of a session, shared by all that sends in it.
#[derive(Clone)]
pub(super) struct Lanes {
    shared: Arc<Shared>,
    /// It knows whether the worker may write, and whether anything will be sent.
    outbox: Outbox,
    /// It knows whether the members of a room are to be fetched since it is encrypted.
    late_members: LateMembers,
    left: LeftRooms,
    limits: Limits,
    events: super::MatrixEventTx,
    /// How long the next that is about to write is held up ([`Self::hold_next`]).
    #[cfg(test)]
    holds: Arc<Mutex<Option<Duration>>>,
}

struct Shared {
    /// The rooms in which something is on its way.
    rooms: Mutex<Rooms>,
    /// How many rooms these are.
    under_way: watch::Sender<usize>,
    /// Whether the session has stopped.
    stopped: watch::Sender<bool>,
}

type Rooms = HashMap<OwnedRoomId, Lane>;

struct Lane {
    /// The piece whose turn it is.
    first: Option<First>,
    /// Those behind it.
    waiting: VecDeque<Piece>,
    /// Something here is not as it was. (Heard by one: [`Lanes::shows`].)
    changed: Arc<Notify>,
}

struct First {
    root: Option<String>,
    since: Instant,
    rest: Rest,
    step: Step,
    /// [`Answer::alone`].
    alone: bool,
}

#[cfg(not(target_family = "wasm"))]
type Work = Box<dyn FnOnce(Turn, Answer) -> BoxFuture<'static, ()> + Send>;
#[cfg(target_family = "wasm")]
type Work = Box<dyn FnOnce(Turn, Answer) -> BoxFuture<'static, ()>>;

/// How many messages of a piece are still to be sent. Whoever puts it into a lane can keep this,
/// for [`Lanes::take_out`].
#[derive(Clone)]
pub(super) struct Rest(Arc<watch::Sender<usize>>);

impl Rest {
    pub(super) fn of(messages: usize) -> Self {
        Self(Arc::new(watch::Sender::new(messages)))
    }

    /// One less.
    fn less(&self) {
        self.0.send_modify(|left| *left = left.saturating_sub(1));
    }

    pub(super) fn left(&self) -> usize {
        *self.0.borrow()
    }

    /// Ends when none is left.
    async fn none_left(&self) {
        let _ = self.0.subscribe().wait_for(|left| *left == 0).await;
    }
}

/// Something to be sent, and the answer it owes.
struct Piece {
    /// The thread it goes to.
    root: Option<String>,
    since: Instant,
    rest: Rest,
    answer: Answer,
    work: Work,
}

impl Lanes {
    pub(super) fn new(events: super::MatrixEventTx, outbox: Outbox, left: LeftRooms) -> Self {
        let shared = Shared {
            rooms: Mutex::default(),
            under_way: watch::Sender::new(0),
            stopped: watch::Sender::new(false),
        };
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser has one thread, and what waits there is not `Send`"
            )
        )]
        let shared = Arc::new(shared);
        Self {
            shared,
            outbox,
            late_members: LateMembers::default(),
            left,
            limits: Limits::default(),
            events,
            #[cfg(test)]
            holds: Arc::default(),
        }
    }

    pub(super) fn set_outbox(&mut self, outbox: Outbox) {
        self.outbox = outbox;
    }

    pub(super) fn set_late_members(&mut self, late_members: LateMembers) {
        self.late_members = late_members;
    }

    #[cfg(test)]
    pub(super) fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// Holds the next that is about to write up for `long`: whatever is written after it could
    /// overtake it there.
    #[cfg(test)]
    pub(super) fn hold_next(&self, long: Duration) {
        *self.holds.lock().unwrap() = Some(long);
    }

    #[cfg(test)]
    async fn may_be_held(&self) {
        let held = self.holds.lock().unwrap().take();
        if let Some(long) = held {
            rt::sleep(long).await;
        }
    }

    fn rooms(&self) -> MutexGuard<'_, Rooms> {
        lock_or_recover(&self.shared.rooms)
    }

    /// Whether the lane of `room` takes nothing more, and why: for what would be begun for
    /// nothing before a [`Self::push`], which asks the same.
    pub(super) fn refuses(&self, room: &RoomId) -> Option<Why> {
        self.closed(&self.rooms(), room)
    }

    fn closed(&self, rooms: &Rooms, room: &RoomId) -> Option<Why> {
        // Asked with the rooms held, as `stop_now` says so: what comes after it finds nobody any
        // more.
        if *self.shared.stopped.borrow() {
            return Some(Why::Stopped);
        }
        if let Some(why) = self.outbox.broken_for_good() {
            return Some(Why::Because(why.to_owned()));
        }
        let most = self.limits.pieces;
        rooms.get(room).filter(|lane| lane.waiting.len() >= most)?;
        tracing::warn!("too much waits to be sent in a room");
        let why = format!("{most} messages wait in this room already");
        Some(Why::Because(why))
    }

    /// Puts `work` into the lane of `room`, behind what is there. Nothing is waited for here: the
    /// order is the one of the calls. `answer` comes back to `work` when its turn has come, which
    /// is over when `work` is. It is `rest` to the user, in the thread `root` if there is one.
    pub(super) fn push<F, Fut>(
        &self,
        room: &RoomId,
        root: Option<String>,
        rest: Rest,
        answer: Answer,
        work: F,
    ) where
        F: FnOnce(Turn, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        let work: Work = Box::new(move |turn, answer| Box::pin(work(turn, answer)));
        let mut piece = Piece {
            root,
            since: Instant::now(),
            rest,
            answer,
            work,
        };
        let mut rooms = self.rooms();
        if let Some(why) = self.closed(&rooms, room) {
            // (The answer is given with its drop, outside.)
            drop(rooms);
            piece.answer.not_sent(why);
            return;
        }
        if let Some(lane) = rooms.get_mut(room) {
            lane.waiting.push_back(piece);
            lane.changed.notify_one();
            return;
        }
        let changed = Arc::new(Notify::new());
        let lane = Lane {
            first: None,
            waiting: VecDeque::from([piece]),
            changed: changed.clone(),
        };
        rooms.insert(room.to_owned(), lane);
        self.shared.under_way.send_replace(rooms.len());
        drop(rooms);
        // Not kept anywhere: it ends with the last piece, and a piece ends with the session.
        drop(rt::spawn(self.clone().run(room.to_owned(), changed)));
    }

    /// The user has taken out one message of the piece that has `rest`, and it is not being written
    /// yet. A piece with nothing left goes without a word, and at once: it waits no longer for its
    /// turn, nor for anything in it ([`Turn::ready`]).
    pub(super) fn take_out(&self, rest: &Rest) {
        let mut gone = None;
        {
            let mut rooms = self.rooms();
            rest.less();
            for lane in rooms.values_mut() {
                lane.changed.notify_one();
                let is_it = |piece: &Piece| Arc::ptr_eq(&piece.rest.0, &rest.0);
                if rest.left() == 0
                    && let Some(at) = lane.waiting.iter().position(is_it)
                {
                    gone = lane.waiting.remove(at);
                }
            }
        }
        if let Some(piece) = gone {
            piece.answer.done();
        }
    }

    /// The next piece in the lane of `room`. An empty lane goes.
    fn next(&self, room: &RoomId) -> Option<Piece> {
        let mut rooms = self.rooms();
        let next = rooms.get_mut(room).and_then(|lane| {
            let next = lane.waiting.pop_front()?;
            lane.first = Some(First {
                root: next.root.clone(),
                since: next.since,
                rest: next.rest.clone(),
                step: Step::Opening,
                alone: next.answer.is_alone(),
            });
            lane.changed.notify_one();
            Some(next)
        });
        if next.is_none() {
            rooms.remove(room);
            self.shared.under_way.send_replace(rooms.len());
        }
        next
    }

    async fn run(self, room: OwnedRoomId, changed: Arc<Notify>) {
        let mut shown = None;
        tokio::select! {
            biased;
            () = self.work_through(&room) => {}
            () = self.shows(&room, &changed, &mut shown) => {}
        }
        if shown.is_some() {
            self.show(&room, None);
        }
    }

    async fn work_through(&self, room: &RoomId) {
        while let Some(piece) = self.next(room) {
            let (answer, work) = (piece.answer, piece.work);
            let turn = Turn::new(self, room, piece.rest);
            // One that panics has answered as it was dropped, and the next one goes on.
            crate::reply_guard::run_or_reply_on_panic(
                "lanes::piece",
                async move { work(turn, answer).await },
                || {},
            )
            .await;
        }
    }

    /// Whether something is here that the app does not know of ([`Answer::alone`]), in a room that
    /// is `asked` about. Also what is being written: until that is done, nobody knows whether the
    /// send queue has it.
    pub(super) fn alone_waits(&self, asked: impl Fn(&RoomId) -> bool) -> bool {
        let rooms = self.rooms();
        let mut lanes = rooms.iter().filter(|(room, _)| asked(room));
        lanes.any(|(_, lane)| {
            lane.first.as_ref().is_some_and(|first| first.alone)
                || lane.waiting.iter().any(|piece| piece.answer.is_alone())
        })
    }

    /// Ends when nothing is on its way.
    pub(super) async fn empty(&self) {
        let mut under_way = self.shared.under_way.subscribe();
        let _ = under_way.wait_for(|rooms| *rooms == 0).await;
    }

    /// The session has stopped: whatever is not being written is given up now, and says so.
    /// Waits for nothing.
    pub(super) fn stop_now(&self) {
        let waited: Vec<Piece> = {
            let mut rooms = self.rooms();
            self.shared.stopped.send_replace(true);
            let waiting = rooms.values_mut().map(|lane| {
                lane.changed.notify_one();
                std::mem::take(&mut lane.waiting)
            });
            waiting.flatten().collect()
        };
        // The last first: each text comes back above those that are back already. (The first of
        // each lane is no longer among them. It ends by itself, after these.)
        waited.into_iter().rev().for_each(drop);
    }

    /// [`Self::stop_now`], and waits for the answer of what is being written.
    pub(super) async fn stop(&self) {
        self.stop_now();
        if rt::timeout(self.limits.stop + STOP_SPARE, self.empty())
            .await
            .is_err()
        {
            tracing::warn!("something that was being sent did not end with the session");
        }
    }
}
