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

use matrix_sdk::Client;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::send_queue::RoomSendQueue;
use tokio::sync::watch;

pub(super) struct Gate {
    /// Whether the write fence is up.
    fence: watch::Receiver<bool>,
    state: Mutex<State>,
    /// Whether the session is over, for one who waits for it.
    over: watch::Sender<bool>,
    /// It notes which rooms would be on, and turns no switch: `send_retry` still does.
    only_notes: bool,
}

struct State {
    /// `None` once the session is over: somebody may have the gate for longer, and must not keep the
    /// stores open with it.
    client: Option<Client>,
    /// The owner has begun. Before that, what still waits from an earlier session may just be taken
    /// back out of the queues.
    begun: bool,
    /// The number of the pause that is on.
    paused: Option<u64>,
    /// How many pauses there were.
    pauses: u64,
    broken: Broken,
    /// Every room that is on. (Nobody else turns one on, so there are no others.) `None` where that
    /// is only noted.
    on: BTreeMap<OwnedRoomId, Option<RoomSendQueue>>,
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
    Broken,
    Fenced,
    Paused,
    NotBegun,
}

/// What became of a room that was to be switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opened {
    Yes,
    No(Shut),
    /// The client does not know this room any more.
    NoSuchRoom,
}

impl Gate {
    /// Turns everything off. The gate lets nobody through before [`Self::begin`].
    pub(super) async fn new(client: Client, fence: watch::Receiver<bool>) -> Self {
        client.send_queue().set_enabled(false).await;
        Self::over_all(client, fence)
    }

    /// Notes only which rooms would be on.
    pub(super) fn that_only_notes(client: Client, fence: watch::Receiver<bool>) -> Self {
        Self {
            only_notes: true,
            ..Self::over_all(client, fence)
        }
    }

    fn over_all(client: Client, fence: watch::Receiver<bool>) -> Self {
        Self {
            fence,
            state: Mutex::new(State {
                client: Some(client),
                begun: false,
                paused: None,
                pauses: 0,
                broken: Broken::No,
                on: BTreeMap::new(),
            }),
            over: watch::Sender::new(false),
            only_notes: false,
        }
    }

    /// (Whoever broke down while it held the lock had put a room into `on` before it turned it on.
    /// So what is there is right.)
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn begin(&self) {
        self.lock().begun = true;
    }

    /// Nothing may be written to the store, and nothing be sent that the page after this one may send
    /// again.
    pub(super) fn is_fenced(&self) -> bool {
        *self.fence.borrow() || crate::matrix::is_browser_write_fenced_any()
    }

    pub(super) fn why_shut(&self) -> Option<Shut> {
        self.why_shut_in(&self.lock())
    }

    fn why_shut_in(&self, state: &State) -> Option<Shut> {
        if state.client.is_none() {
            return Some(Shut::Over);
        }
        match state.broken {
            Broken::ForGood => return Some(Shut::BrokenForGood),
            Broken::ForNow => return Some(Shut::Broken),
            Broken::No => {}
        }
        if self.is_fenced() {
            Some(Shut::Fenced)
        } else if state.paused.is_some() {
            Some(Shut::Paused)
        } else if !state.begun {
            Some(Shut::NotBegun)
        } else {
            None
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
            .and_then(|client| client.get_room(room));
        let Some(known) = known else {
            return Opened::NoSuchRoom;
        };
        if self.only_notes {
            state.on.insert(room.to_owned(), None);
            return Opened::Yes;
        }
        let queue = known.send_queue();
        // Noted first, so that whoever shuts the gate next misses none.
        state.on.insert(room.to_owned(), Some(queue.clone()));
        // Also if the SDK should have it on already: after a failure nobody can say.
        queue.set_enabled(true);
        Opened::Yes
    }

    /// Switches `room` off. (One that is not on here is left alone: to ask the SDK for its queue makes
    /// it begin its work there.)
    pub(super) fn close(&self, room: &RoomId) {
        if let Some(Some(queue)) = self.lock().on.remove(room) {
            queue.set_enabled(false);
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
            let on = state.on.get(room).map(Option::as_ref);
            is_open && on.is_none_or(|on| on.is_some_and(|on| !on.is_enabled()))
        });
        rooms
    }

    /// The app is paused: nothing is on when this returns, and nothing goes on. No word is needed from
    /// the owner for it.
    pub(super) fn pause(&self) {
        let mut state = self.lock();
        state.pauses += 1;
        state.paused = Some(state.pauses);
        state.turn_all_off();
    }

    /// The number of the pause that is on.
    pub(super) fn pause_number(&self) -> Option<u64> {
        self.lock().paused
    }

    /// The pause `number` is over. `false` if it is not the one that is on: the app was paused again
    /// before the owner heard that it goes on, and stays paused.
    pub(super) fn resume(&self, number: u64) -> bool {
        self.lock().paused.take_if(|on| *on == number).is_some()
    }

    /// The owner has broken down.
    pub(super) fn breaks(&self) {
        let mut state = self.lock();
        if state.broken == Broken::No {
            state.broken = Broken::ForNow;
        }
        state.turn_all_off();
    }

    /// The owner is there again.
    pub(super) fn is_mended(&self) {
        let mut state = self.lock();
        if state.broken == Broken::ForNow {
            state.broken = Broken::No;
        }
    }

    /// The owner does not come back. `false` if that is known, or is as it should be: the session is
    /// over.
    pub(super) fn breaks_for_good(&self) -> bool {
        let mut state = self.lock();
        let is_news = state.client.is_some() && state.broken != Broken::ForGood;
        state.broken = Broken::ForGood;
        state.turn_all_off();
        is_news
    }

    /// The session is over. Nothing takes that back.
    pub(super) fn ends(&self) {
        let mut state = self.lock();
        state.turn_all_off();
        let client = state.client.take();
        drop(state);
        self.over.send_replace(true);
        // (Maybe the last one there is, and then a lot goes with it. Nobody is to wait for that.)
        drop(client);
    }

    pub(super) fn is_over(&self) -> bool {
        self.lock().client.is_none()
    }

    /// Ends when the session is over, also if it is already.
    pub(super) async fn until_over(&self) {
        // (An error would say that nobody is left to end it. The one who does is here.)
        let _ = self.over.subscribe().wait_for(|is_over| *is_over).await;
    }

    #[cfg(test)]
    pub(super) fn only_notes(&self) -> bool {
        self.only_notes
    }

    #[cfg(test)]
    pub(super) fn on(&self) -> Vec<OwnedRoomId> {
        self.lock().on.keys().cloned().collect()
    }
}

impl State {
    /// (What is on its way to the server arrives all the same.)
    fn turn_all_off(&mut self) {
        for queue in std::mem::take(&mut self.on).into_values().flatten() {
            queue.set_enabled(false);
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
