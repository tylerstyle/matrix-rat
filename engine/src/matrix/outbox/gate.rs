//! The gate: the only code that turns the switch of a send queue.
//!
//! The SDK has a switch for all rooms, and each room has one of its own. The one for all is turned
//! off once, as the gate is made, and never on again: the SDK turns every room on with it, whatever
//! holds that room. While it is off a room that is opened for the first time is off, and one that is
//! switched on by itself sends all the same.
//!
//! # Why the rules alone do not do
//!
//! The owner works out by the [`super::rules`] which rooms may send. It is a task of its own that
//! hears of one thing after the other. But once the app is paused, or the session is over, nothing
//! may go out from that very moment on: a page that the browser freezes has no time to wait for
//! anybody. So the session loop shuts the gate itself, without asking and without waiting, also while
//! the owner is busy or has just broken down. The owner still hears of it, and its rules come to the
//! same. It can only open what the gate lets through, so what it had in mind before does no harm.
//!
//! # Whose word counts
//!
//! Whoever refuses to take a message (the lanes, what goes out past the queues, an agent) asks the
//! gate ([`Gate::why_shut`]) and not what the owner said last: when the owner is gone, that stays as
//! it was.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::send_queue::RoomSendQueue;
use matrix_sdk::{Client, RoomState};
use tokio::sync::watch;

use crate::matrix::fence::WentUp;

pub(super) struct Gate {
    /// Whether the write fence is up.
    fence: watch::Receiver<bool>,
    state: Mutex<State>,
    /// Why it is shut, whatever the fence does: for those who wait for that to change.
    shut: watch::Sender<Option<Shut>>,
}

struct State {
    /// `None` once the session is over: somebody may have the gate for longer, and must not keep the
    /// stores open with it. (And where there is none from the beginning: [`Gate::of_nobody`].)
    client: Option<Client>,
    over: bool,
    /// The owner has begun. Before that, what still waits from an earlier session may just be taken
    /// back out of the queues.
    begun: bool,
    /// The number of the pause that is on.
    paused: Option<u64>,
    /// How many pauses there were.
    pauses: u64,
    broken: Broken,
    /// Every room that is on. (Nobody else turns one on, so there are no others.)
    on: BTreeMap<OwnedRoomId, RoomSendQueue>,
}

/// Whether the owner has broken down.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Broken {
    No,
    /// It is started again in a moment.
    ForNow,
    ForGood,
}

/// Why nothing may be sent, in any room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::matrix) enum Shut {
    /// The session is over.
    Over,
    /// The owner has broken down too often. Nothing is sent before the app is started again.
    BrokenForGood,
    Fenced,
    /// The owner has broken down, and is started again in a moment.
    Broken,
    Paused,
    NotBegun,
}

/// What became of a room that was to be switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opened {
    Yes,
    No(Shut),
    /// The user is in no such room (any more).
    NoSuchRoom,
}

impl Gate {
    /// Turns everything off. The gate lets nobody through before [`Self::begin`].
    #[expect(
        clippy::disallowed_methods,
        reason = "this is the gate, and nobody else has a hand on a switch"
    )]
    pub(super) async fn new(client: Client, fence: watch::Receiver<bool>) -> Self {
        client.send_queue().set_enabled(false).await;
        Self::over_all_of(Some(client), fence)
    }

    /// Without a session: it has no room to turn on, and only the fence shuts it.
    pub(super) fn of_nobody(fence: watch::Receiver<bool>) -> Self {
        let gate = Self::over_all_of(None, fence);
        gate.begin();
        gate
    }

    fn over_all_of(client: Option<Client>, fence: watch::Receiver<bool>) -> Self {
        Self {
            fence,
            state: Mutex::new(State {
                client,
                over: false,
                begun: false,
                paused: None,
                pauses: 0,
                broken: Broken::No,
                on: BTreeMap::new(),
            }),
            shut: watch::Sender::new(Some(Shut::NotBegun)),
        }
    }

    /// (Whoever broke down while it held the lock had put a room into `on` before it turned it on.
    /// So what is there is right.)
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has `change` happen, turns everything off if the gate is shut by it, and tells those who wait.
    fn changes<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.lock();
        let result = change(&mut state);
        let shut = state.why_shut();
        if shut.is_some() {
            state.turn_all_off();
        }
        // Under the lock, so that what is told last is what holds.
        self.shut.send_if_modified(|told| {
            let is_new = *told != shut;
            *told = shut;
            is_new
        });
        result
    }

    pub(super) fn begin(&self) {
        self.changes(|state| state.begun = true);
    }

    /// Nothing may be written to the store, and nothing be sent that the page after this one may send
    /// again.
    pub(super) fn is_fenced(&self) -> bool {
        *self.fence.borrow() || crate::matrix::is_browser_write_fenced_any()
    }

    /// For whoever has to know whether it goes up from now on.
    pub(super) fn fence_from_now(&self) -> WentUp {
        WentUp::from_now(&self.fence)
    }

    pub(super) fn why_shut(&self) -> Option<Shut> {
        self.why_shut_in(&self.lock())
    }

    fn why_shut_in(&self, state: &State) -> Option<Shut> {
        match state.why_shut() {
            // Nothing takes these back.
            Some(shut @ (Shut::Over | Shut::BrokenForGood)) => Some(shut),
            _ if self.is_fenced() => Some(Shut::Fenced),
            shut => shut,
        }
    }

    /// Switches `room` on, if the gate is not shut. Each room asks anew, so what shuts the gate in the
    /// middle of several stops the rest.
    pub(super) fn open(&self, room: &RoomId) -> Opened {
        let mut state = self.lock();
        if let Some(why) = self.why_shut_in(&state) {
            // Nobody has shut the gate for the fence: whoever puts it up knows nothing of the gate.
            state.turn_all_off();
            return Opened::No(why);
        }
        let known = state
            .client
            .as_ref()
            .and_then(|client| client.get_room(room))
            .filter(|room| room.state() == RoomState::Joined);
        let Some(known) = known else {
            return Opened::NoSuchRoom;
        };
        let queue = known.send_queue();
        // Noted first, so that whoever shuts the gate next misses none.
        state.on.insert(room.to_owned(), queue.clone());
        // Also if the SDK should have it on already: after a failure nobody can say.
        turn(&queue, true);
        Opened::Yes
    }

    /// Switches `room` off. (One that is not on here is left alone: to ask the SDK for its queue makes
    /// it begin its work there.)
    pub(super) fn close(&self, room: &RoomId) {
        if let Some(queue) = self.lock().on.remove(room) {
            turn(&queue, false);
        }
    }

    /// Those of `rooms`, which the owner has on, that are off. The SDK turns one off by itself when a
    /// message fails. (One that is off here as well should not be. It is named all the same, so that it
    /// does not stay so.) While the gate is shut there are none: all are off, and the owner hears of
    /// that in another way.
    pub(super) fn went_off(&self, mut rooms: Vec<OwnedRoomId>) -> Vec<OwnedRoomId> {
        let state = self.lock();
        let is_open = self.why_shut_in(&state).is_none();
        rooms.retain(|room| {
            let on = state.on.get(room);
            is_open && on.is_none_or(|on| !on.is_enabled())
        });
        rooms
    }

    /// The app is paused: nothing is on when this returns, and nothing goes on. No word is needed from
    /// the owner for it.
    pub(super) fn pause(&self) {
        self.changes(|state| {
            state.pauses += 1;
            state.paused = Some(state.pauses);
        });
    }

    /// The number of the pause that is on.
    pub(super) fn pause_number(&self) -> Option<u64> {
        self.lock().paused
    }

    /// The pause `number` is over. `false` if it is not the one that is on: the app was paused again
    /// before the owner heard that it goes on, and stays paused.
    pub(super) fn resume(&self, number: u64) -> bool {
        self.changes(|state| state.paused.take_if(|on| *on == number).is_some())
    }

    /// The owner has broken down.
    pub(super) fn breaks(&self) {
        self.changes(|state| {
            if state.broken == Broken::No {
                state.broken = Broken::ForNow;
            }
        });
    }

    /// The owner is there again.
    pub(super) fn is_mended(&self) {
        self.changes(|state| {
            if state.broken == Broken::ForNow {
                state.broken = Broken::No;
            }
        });
    }

    /// The owner does not come back. `false` if that is known, or is as it should be: the session is
    /// over.
    pub(super) fn breaks_for_good(&self) -> bool {
        self.changes(|state| {
            let is_news = !state.over && state.broken != Broken::ForGood;
            if is_news {
                state.broken = Broken::ForGood;
            }
            is_news
        })
    }

    /// The session is over. Nothing takes that back.
    pub(super) fn ends(&self) {
        let client = self.changes(|state| {
            state.over = true;
            state.client.take()
        });
        // (Maybe the last one there is, and then a lot goes with it. Nobody is to wait for that.)
        drop(client);
    }

    pub(super) fn is_over(&self) -> bool {
        self.lock().over
    }

    /// Ends when the session is over, also if it is already.
    pub(super) async fn until_over(&self) {
        let mut shut = self.shut.subscribe();
        // (An error would say that nobody is left to end it. The one who does is here.)
        let _ = shut.wait_for(|shut| *shut == Some(Shut::Over)).await;
    }

    /// Changes when the gate is shut or opened, by the fence and by anything else.
    pub(super) fn changed_by(&self) -> (watch::Receiver<bool>, watch::Receiver<Option<Shut>>) {
        let mut fence = self.fence.clone();
        fence.mark_unchanged();
        (fence, self.shut.subscribe())
    }

    #[cfg(test)]
    pub(super) fn on(&self) -> Vec<OwnedRoomId> {
        self.lock().on.keys().cloned().collect()
    }
}

/// Every switch of a room is turned here (`clippy.toml` refuses it anywhere else).
#[expect(
    clippy::disallowed_methods,
    reason = "this is the gate, and nobody else has a hand on a switch"
)]
fn turn(queue: &RoomSendQueue, on: bool) {
    queue.set_enabled(on);
}

impl State {
    /// Why nobody is let through, whatever the fence does.
    fn why_shut(&self) -> Option<Shut> {
        if self.over {
            return Some(Shut::Over);
        }
        match self.broken {
            Broken::ForGood => Some(Shut::BrokenForGood),
            Broken::ForNow => Some(Shut::Broken),
            Broken::No if self.paused.is_some() => Some(Shut::Paused),
            Broken::No if !self.begun => Some(Shut::NotBegun),
            Broken::No => None,
        }
    }

    /// (What is on its way to the server arrives all the same.)
    fn turn_all_off(&mut self) {
        for queue in std::mem::take(&mut self.on).into_values() {
            turn(&queue, false);
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
