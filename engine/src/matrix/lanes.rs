//! What is written in a room goes into its send queue in the order it was written in: each room
//! has a lane, and in a lane one piece comes after the other. A room that has to wait (for a
//! list of members, for its store) holds back no other.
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
//! A message is in the chat as soon as the send queue has it, and until then it is nowhere to be
//! seen. So where something has waited for longer than a moment ([`Limits::moment`]), the app is
//! told how much waits, and for what ([`MatrixEvent::SendsWait`]).

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Result, anyhow};
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::{BoxFuture, Room, SendOutsideWasm};
use tokio::sync::{Notify, watch};

use super::late_members::LateMembers;
use super::left::LeftRooms;
use super::{MatrixEvent, Owed, Unfenced};
use crate::locks::lock_or_recover;
use crate::rt;
use crate::time::Instant;

#[cfg(test)]
mod tests;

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
    /// It knows, too, whether the worker may write.
    late_members: LateMembers,
    unfenced: Unfenced,
    left: LeftRooms,
    limits: Limits,
    events: super::MatrixEventTx,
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
    messages: usize,
    step: Step,
}

/// What the first in a lane waits for. (`Debug` by hand: a file's name is the user's.)
#[derive(Clone, PartialEq, Eq)]
pub enum Step {
    /// The room, or the thread, is being opened.
    Opening,
    /// The server is asked for the message this belongs to: "the message you answer".
    Loading(&'static str),
    /// The server is asked how large a file may be.
    Limit,
    /// The metadata of all pictures is looked at before the first is sent.
    Metadata,
    /// The file of this name is read, and a picture made ready.
    Reading(String),
    /// This tab may not write now: another one does.
    Fence,
    /// Who is in the room.
    Members,
    /// Something else is being changed in the room's send queue.
    Earlier,
    /// It is being written.
    Writing,
}

impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Opening => "Opening",
            Self::Loading(_) => "Loading",
            Self::Limit => "Limit",
            Self::Metadata => "Metadata",
            Self::Reading(_) => "Reading",
            Self::Fence => "Fence",
            Self::Members => "Members",
            Self::Earlier => "Earlier",
            Self::Writing => "Writing",
        })
    }
}

/// What has waited in a room for longer than a moment. (`Debug` by hand: no ids.)
#[derive(Clone, PartialEq, Eq)]
pub struct Waiting {
    /// How many messages, in the room itself (`None`) and in each thread (its first message).
    pub messages: Vec<(Option<String>, usize)>,
    /// Which of these the first one is in, for which the others wait.
    pub first: Option<String>,
    /// What that one waits for.
    pub step: Step,
}

impl std::fmt::Debug for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let all: usize = self.messages.iter().map(|(_, n)| n).sum();
        write!(f, "{all} for {:?}", self.step)
    }
}

/// Why something was not sent. (No `Debug`: the words may be the server's.)
pub(super) enum Why {
    /// The session stopped before it came to it.
    Stopped,
    /// It ended while it was written, with the session or by a panic: it may go out all the same.
    Unsure,
    /// Something else, in words for the user.
    Because(String),
}

#[cfg(not(target_family = "wasm"))]
type NotSent = Box<dyn Fn(Why) -> Option<MatrixEvent> + Send>;
#[cfg(target_family = "wasm")]
type NotSent = Box<dyn Fn(Why) -> Option<MatrixEvent>>;

/// What a piece owes the app. Dropped, it says what is owed by then: that the session stopped,
/// if nothing else is known.
pub(super) struct Answer {
    owed: Owed,
    tells: NotSent,
    /// Whether it says that the session stopped, which is not what a panic is told as.
    stopped: bool,
}

impl Answer {
    /// `not_sent` makes the answer for each way not to be sent.
    pub(super) fn new(
        events: super::MatrixEventTx,
        not_sent: impl Fn(Why) -> MatrixEvent + SendOutsideWasm + 'static,
    ) -> Self {
        Self {
            owed: Owed::new(events, not_sent(Why::Stopped)),
            tells: Box::new(move |why| Some(not_sent(why))),
            stopped: true,
        }
    }

    /// Of something that says by itself what becomes of it.
    pub(super) fn elsewhere(events: super::MatrixEventTx) -> Self {
        Self {
            owed: Owed::nothing(events),
            tells: Box::new(|_| None),
            stopped: true,
        }
    }

    /// What was owed until now is done, and something else is owed from here on.
    pub(super) fn next(
        &mut self,
        not_sent: impl Fn(Why) -> MatrixEvent + SendOutsideWasm + 'static,
    ) {
        self.tells = Box::new(move |why| Some(not_sent(why)));
        self.not_sent(Why::Stopped);
    }

    pub(super) fn give(mut self, answer: MatrixEvent) {
        self.owe(answer);
    }

    /// It is in the send queue, and there is nothing to be said of it.
    pub(super) fn done(mut self) {
        self.stopped = false;
        self.owed.owe_nothing();
    }

    /// What was to be written was not, after all: it is as it was before [`Turn::write`].
    pub(super) fn nothing_written(&mut self) {
        self.not_sent(Why::Stopped);
    }

    /// Not sent, because of `why`, in words for the user.
    pub(super) fn refuse(mut self, why: String) {
        self.not_sent(Why::Because(why));
    }

    /// From here on, it says `answer`.
    pub(super) fn owe(&mut self, answer: MatrixEvent) {
        self.stopped = false;
        self.owed.owe(answer);
    }

    /// From here on, it says that it was not sent because of `why`.
    pub(super) fn not_sent(&mut self, why: Why) {
        self.stopped = matches!(why, Why::Stopped);
        match (self.tells)(why) {
            Some(answer) => self.owed.owe(answer),
            None => self.owed.owe_nothing(),
        }
    }
}

impl Drop for Answer {
    /// A panic while it was made ready: the session goes on, and is not to be blamed.
    fn drop(&mut self) {
        if std::thread::panicking() && self.stopped {
            self.not_sent(Why::Because("unexpected error".to_owned()));
        }
    }
}

#[cfg(not(target_family = "wasm"))]
type Work = Box<dyn FnOnce(Turn, Answer) -> BoxFuture<'static, ()> + Send>;
#[cfg(target_family = "wasm")]
type Work = Box<dyn FnOnce(Turn, Answer) -> BoxFuture<'static, ()>>;

/// Something to be sent, and the answer it owes.
struct Piece {
    /// The thread it goes to.
    root: Option<String>,
    since: Instant,
    messages: usize,
    answer: Answer,
    work: Work,
}

impl Lanes {
    pub(super) fn new(
        events: super::MatrixEventTx,
        late_members: LateMembers,
        left: LeftRooms,
    ) -> Self {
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
            late_members,
            unfenced: Unfenced::never(),
            left,
            limits: Limits::default(),
            events,
        }
    }

    pub(super) fn set_late_members(&mut self, late_members: LateMembers) {
        self.late_members = late_members;
    }

    /// Where it hears that the worker may write again.
    pub(super) fn set_unfenced(&mut self, unfenced: Unfenced) {
        self.unfenced = unfenced;
    }

    #[cfg(test)]
    pub(super) fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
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
        let most = self.limits.pieces;
        rooms.get(room).filter(|lane| lane.waiting.len() >= most)?;
        tracing::warn!("too much waits to be sent in a room");
        let why = format!("{most} messages wait in this room already");
        Some(Why::Because(why))
    }

    /// Puts `work` into the lane of `room`, behind what is there. Nothing is waited for here: the
    /// order is the one of the calls. `answer` comes back to `work` when its turn has come, which
    /// is over when `work` is. It is `messages` to the user, in the thread `root` if there is one.
    pub(super) fn push<F, Fut>(
        &self,
        room: &RoomId,
        root: Option<String>,
        messages: usize,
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
            messages,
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

    /// The next piece in the lane of `room`. An empty lane goes.
    fn next(&self, room: &RoomId) -> Option<Piece> {
        let mut rooms = self.rooms();
        let next = rooms.get_mut(room).and_then(|lane| {
            let next = lane.waiting.pop_front()?;
            lane.first = Some(First {
                root: next.root.clone(),
                since: next.since,
                messages: next.messages,
                step: Step::Opening,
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
        while let Some(Piece { answer, work, .. }) = self.next(room) {
            let turn = Turn {
                stopped: self.shared.stopped.subscribe(),
                lanes: self.clone(),
                room: room.to_owned(),
                loads_for: self.limits.original,
            };
            // One that panics has answered as it was dropped, and the next one goes on.
            crate::reply_guard::run_or_reply_on_panic(
                "lanes::piece",
                async move { work(turn, answer).await },
                || {},
            )
            .await;
        }
    }

    /// Changes what is known of the first in the lane of `room`.
    fn first(&self, room: &RoomId, change: impl FnOnce(&mut First)) {
        let mut rooms = self.rooms();
        let Some(lane) = rooms.get_mut(room) else {
            return;
        };
        if let Some(first) = &mut lane.first {
            change(first);
            lane.changed.notify_one();
        }
    }

    fn show(&self, room: &RoomId, waiting: Option<Waiting>) {
        let room_id = room.to_string();
        let _ = self
            .events
            .send(MatrixEvent::SendsWait { room_id, waiting });
    }

    /// Tells the app what waits in `room` while that takes longer than a moment, and keeps in
    /// `shown` what it told last. Goes on for as long as it is let.
    async fn shows(&self, room: &RoomId, changed: &Notify, shown: &mut Option<Waiting>) {
        loop {
            let (left, waiting) = self.waits(room);
            if *shown != waiting {
                self.show(room, waiting.clone());
                *shown = waiting;
            }
            match left {
                Some(left) => {
                    let _ = rt::timeout(left, changed.notified()).await;
                }
                None => changed.notified().await,
            }
        }
    }

    /// What has waited in `room` for longer than a moment, or how long that is still to go. What is
    /// first came first, so nothing behind it has waited longer.
    fn waits(&self, room: &RoomId) -> (Option<Duration>, Option<Waiting>) {
        let rooms = self.rooms();
        let Some((first, waiting)) = rooms
            .get(room)
            .and_then(|lane| Some((lane.first.as_ref()?, &lane.waiting)))
        else {
            return (None, None);
        };
        let left = self.limits.moment.saturating_sub(first.since.elapsed());
        if !left.is_zero() {
            return (Some(left), None);
        }
        let mut messages = vec![(first.root.clone(), first.messages)];
        for piece in waiting {
            match messages.iter_mut().find(|(root, _)| *root == piece.root) {
                Some((_, n)) => *n += piece.messages,
                None => messages.push((piece.root.clone(), piece.messages)),
            }
        }
        let waiting = Waiting {
            messages,
            first: first.root.clone(),
            step: first.step.clone(),
        };
        (None, Some(waiting))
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
            let waiting = rooms.values_mut().map(|lane| &mut lane.waiting);
            waiting.flat_map(std::mem::take).collect()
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

/// What a piece can do once it is the first in its lane. Whatever waits here ends with the
/// session, and then the piece has nothing more to do: its answer is right as it is.
pub(super) struct Turn {
    lanes: Lanes,
    room: OwnedRoomId,
    stopped: watch::Receiver<bool>,
    /// What is left of [`Limits::original`].
    loads_for: Duration,
}

impl Turn {
    pub(super) fn limits(&self) -> Limits {
        self.lanes.limits
    }

    /// What it waits for from here on, for the user.
    pub(super) fn at(&self, step: Step) {
        self.lanes.first(&self.room, |first| first.step = step);
    }

    /// One message of it is with the send queue, or will not be sent, and the others wait on.
    pub(super) fn one_done(&self) {
        self.lanes.first(&self.room, |first| {
            first.messages = first.messages.saturating_sub(1);
        });
    }

    /// Does `work`, which sends nothing and may be given up. `None` if the session has stopped.
    pub(super) async fn ready<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = has_stopped(&mut self.stopped) => None,
            made = work => Some(made),
        }
    }

    /// [`Self::ready`] for `work` that may have to ask the server for the message that is
    /// answered or changed. It fails if that takes longer than [`Limits::original`], all of it in
    /// this turn together: `what` could not be loaded then.
    pub(super) async fn load<T>(
        &mut self,
        what: &'static str,
        work: impl Future<Output = Result<T>>,
    ) -> Option<Result<T>> {
        self.at(Step::Loading(what));
        let started = Instant::now();
        let made = self.ready(rt::timeout(self.loads_for, work)).await;
        self.loads_for = self.loads_for.saturating_sub(started.elapsed());
        made.map(|made| made.unwrap_or_else(|_| Err(anyhow!("{what} could not be loaded in time"))))
    }

    /// Does `work`, which puts something into the send queue of `room`, as soon as that may be.
    /// `None` if it may not, or if the session has stopped and it took too long: `answer` says so
    /// then.
    pub(super) async fn write<T>(
        &mut self,
        room: &Room,
        answer: &mut Answer,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        self.may_write(room).await?;
        self.at(Step::Writing);
        if !super::rooms::is_joined(room, &self.lanes.left) {
            let why = super::rooms::NOT_IN_THIS_ROOM;
            answer.not_sent(Why::Because(why.to_owned()));
            return None;
        }
        answer.not_sent(Why::Unsure);
        let long = self.lanes.limits.stop;
        let too_long = async {
            has_stopped(&mut self.stopped).await;
            rt::sleep(long).await;
        };
        tokio::select! {
            biased;
            done = work => Some(done),
            () = too_long => {
                tracing::warn!("the store took too long for something that was being sent");
                None
            }
        }
    }

    /// Waits until something may go into the send queue of `room`: the worker may write, the
    /// list of members was looked at that it is encrypted for, and nobody holds the store of the
    /// queue. `None` if the session has stopped.
    ///
    /// The deletion of a message that was on its way holds that store for as long as the server
    /// takes to answer, minutes maybe. Whoever waited for it in the middle of writing could not be
    /// given up any more, so it is waited for here. A deletion that begins between this and the
    /// write still gets in between: that is what [`Limits::stop`] bounds.
    async fn may_write(&mut self, room: &Room) -> Option<()> {
        let lanes = self.lanes.clone();
        let here = self.room.clone();
        let at = |step| lanes.first(&here, |first| first.step = step);
        loop {
            let may = |lanes: &Lanes| !lanes.late_members.is_fenced();
            // Raced against the end of the session alone, which drops it: a read of the store that
            // is left half done would hold up everybody else.
            self.ready(async {
                at(Step::Fence);
                let unfenced = lanes.unfenced.clone();
                unfenced.while_fenced(|| !may(&lanes)).await;
                at(Step::Members);
                lanes.late_members.before_queueing(room).await;
                if may(&lanes) {
                    at(Step::Earlier);
                    // It only reads, once it has the store. (A queue that is opened for the first
                    // time in a session also sees to the deletions that wait in it. The timeline
                    // has opened this one before. And what goes wrong here goes wrong with the
                    // message, too, and is told there.)
                    let _ = room.send_queue().subscribe().await;
                }
            })
            .await?;
            // Nothing is waited for from here to the write.
            if *self.stopped.borrow() {
                return None;
            }
            if may(&lanes) {
                return Some(());
            }
        }
    }
}

async fn has_stopped(stopped: &mut watch::Receiver<bool>) {
    // (An error is that the lanes are gone, and with them the session.)
    let _ = stopped.wait_for(|stopped| *stopped).await;
}
