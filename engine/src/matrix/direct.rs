//! What goes out past the send queue, and the one place where it asks before it does.
//!
//! What the user writes goes into the SDK's send queue, which keeps it until it has gone out, tries
//! again, and is started and stopped as the connection comes and goes (`lanes`, `outbox`). Some
//! things go to the server directly instead, because somebody waits for the answer or because the
//! queue has no place for them: a forwarded message, the end of a poll, what an agent sends
//! (`agent`), declining a call, the request to verify somebody in a chat, and taking a reaction
//! back. Nothing holds those back by itself. So right before they are sent, after all that had to be
//! fetched or prepared for them, they ask the [`Door`]:
//!
//! - whether they may go out at all ([`Blocked`]): not once the session has ended, nor while the
//!   page is paused or another one has its place (the write fence, see `fence`), nor into a room
//!   that the user has left. The first of these hold for the queues, too, and the door asks the same
//!   gate as those ([`Outbox::why_shut`]);
//! - whether it is known for whom they are encrypted. After a start or an outage somebody may have
//!   come or gone, or logged in on a new device, and what goes out before that is heard can never
//!   be read there. The door waits for the sync and the room list and asks for what may be missing
//!   (`late_members`, `late_devices`), for a while: a message that goes out late, or not at all, is
//!   worse than one that a new device cannot read. What was missed, and for how long that is waited
//!   for, is the same for the queues, and told by their owner ([`Outbox::session`]).
//!
//! And they are sent through [`Door::send`], which gives them up when the fence goes up: the page
//! that has the place now would find its stores written to by this one.
//!
//! What the user is told if it fails, and what a second try needs then, is in `tries`. Whether a room
//! is encrypted has to be known before all that, and is asked behind the door, too (`encrypted`). So
//! is who is in it, for whoever wants to know (`members`), and which identity somebody has
//! (`identities`). Timelines are opened there for the same reason (`timelines`): the SDK asks the first
//! of these by itself for that.
//!
//! The bytes of a big file in the browser go up beside the queue as well (`big_upload`), but not the
//! message about them. They are not for anybody yet, so they only wait until the door
//! [opens](Door::opens).
//!
//! What this does not close:
//! - A pause does not stop what is on its way already. A file is sent by the SDK in one go, upload
//!   and message, so the message may go out after a pause that began during the upload.
//! - Nor does the door look again after that upload. Who logs in on a new device meanwhile is told by
//!   the sync, which runs then.
//! - The devices of the people in a room are asked for once as an outage of the sync begins and once
//!   as it ends ([`Session::outage`](super::outbox::rules::session::Session::outage)), not for each
//!   message. And if the server was silent when they were asked for, here or for the queues, nobody
//!   waits for another answer in that outage.
//! - For a reaction the door does not ask whether it has gone out yet: while nothing may go out, one
//!   that waits in the send queue still is not taken back either.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::{Room, RoomState};
use tokio::sync::Semaphore;

use super::late_devices::{self, LateDevices};
use super::late_members::{LateMembers, may_be_encrypted};
use super::left::LeftRooms;
use super::outbox::{self, Devices, Input, Outbox, Shut};
use super::requests;
use crate::rt;
use crate::time::Instant;

mod encrypted;
mod identities;
mod members;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
mod timelines;
mod tries;

pub(super) use encrypted::Unsaid;
#[cfg(test)]
pub(super) use identities::identity_now;
pub use tries::{Attempt, DirectSend};
pub(super) use tries::{NotSent, Try, Way};

/// How long the end of a pause is waited for before what is left of the patience is looked at
/// again. (Counted in such steps: the clock goes on while the browser has a page frozen, and nobody
/// could use that time.)
const PAUSE_STEP: Duration = Duration::from_millis(250);

/// How long a message waits at most until it is known for whom it is encrypted: for the room list
/// as long as the send queues do, and then for the devices.
pub(super) const PATIENCE: Duration =
    Duration::from_secs(super::LIST_PATIENCE.as_secs() + late_devices::ANSWER.as_secs());

/// Why something does not go out now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Blocked {
    /// The session has ended.
    Over,
    /// Nothing goes out any more before the app is started again: whoever turns the send queues has
    /// broken down.
    Broken,
    /// Another page has the place of this one, or is about to.
    Fenced,
    /// The page is paused, and has not gone on in time.
    Paused,
    /// Whoever turns the send queues has not begun yet, or has just broken down, and was not there
    /// (again) in time.
    NotReady,
    /// The user is not in the room any more.
    NotJoined,
}

/// For the user, behind what could not be done.
impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Over => "the session has ended",
            Self::Broken => outbox::BROKEN,
            Self::Fenced => "another tab is in use",
            Self::Paused => "this tab is paused",
            Self::NotReady => "nothing can be sent at the moment",
            Self::NotJoined => super::rooms::NOT_IN_THIS_ROOM,
        })
    }
}

/// Why it is not known whether something went out that was on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GivenUp {
    /// The write fence went up.
    Fenced,
    /// No answer came in time.
    TimedOut,
}

impl GivenUp {
    /// For the user: it may be `done`.
    pub(super) fn in_words(self, done: &'static str) -> String {
        match self {
            Self::TimedOut => requests::unsure(done),
            Self::Fenced => format!("It is not known whether {done}: {}", Blocked::Fenced),
        }
    }
}

/// The rooms of which the server told the devices since the outage of this number.
#[derive(Default)]
struct Told {
    outage: u64,
    rooms: HashSet<OwnedRoomId>,
}

/// See the head of this file. One for each session; its clones are the same door.
#[derive(Clone)]
pub(super) struct Door(Arc<Inner>);

struct Inner {
    /// It knows whether anything may go out, and what is known of the session.
    outbox: Outbox,
    left: LeftRooms,
    late_members: LateMembers,
    late_devices: LateDevices,
    devices_told: Mutex<Told>,
    /// A place for each list of members that is loaded now ([`Door::see_to_the_members`]).
    lists: Semaphore,
}

/// The door of a session that never pauses and knows everybody: for what is used without a
/// session.
impl Default for Door {
    fn default() -> Self {
        Self::new(
            Outbox::nobody(),
            LateMembers::default(),
            LateDevices::default(),
            LeftRooms::default(),
        )
    }
}

impl Door {
    /// Open for every room but those that were `left`.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn knowing(left: LeftRooms) -> Self {
        let (members, devices) = Default::default();
        Self::new(Outbox::nobody(), members, devices, left)
    }

    /// Open as long as this `fence` is down.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn behind(fence: &tokio::sync::watch::Sender<bool>) -> Self {
        let (members, devices) = Default::default();
        let outbox = Outbox::nobody_behind(fence.subscribe());
        Self::new(outbox, members, devices, LeftRooms::default())
    }

    /// Open while this session lets everything out.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn of(session: &outbox::ByHand) -> Self {
        let (members, devices) = Default::default();
        Self::new(session.outbox(), members, devices, LeftRooms::default())
    }

    pub(super) fn new(
        outbox: Outbox,
        late_members: LateMembers,
        late_devices: LateDevices,
        left: LeftRooms,
    ) -> Self {
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; the room list holds JS handles that are not Send, while natively the door is shared between tasks"
            )
        )]
        Self(Arc::new(Inner {
            outbox,
            left,
            late_members,
            late_devices,
            devices_told: Mutex::default(),
            lists: Semaphore::new(members::AT_ONCE),
        }))
    }

    /// Whether something may go out in this session now.
    pub(super) fn check_session(&self) -> Result<(), Blocked> {
        let outbox = &self.0.outbox;
        Err(match outbox.why_shut() {
            Some(Shut::Over) => Blocked::Over,
            Some(Shut::BrokenForGood) => Blocked::Broken,
            Some(Shut::Fenced) => Blocked::Fenced,
            Some(Shut::Paused) => Blocked::Paused,
            Some(Shut::Broken | Shut::NotBegun) => Blocked::NotReady,
            // The pause is over, and what it means for the devices and the members is told in a
            // moment.
            None if outbox.session().borrow().is_paused() => Blocked::Paused,
            None => return Ok(()),
        })
    }

    /// Ends when something may go out in this session, at once or whenever that is, or says that the
    /// user is not in `room`: at once, or after the wait if they left it meanwhile. This is for the
    /// bytes of a big file: much has been done for them by then, and nobody waits for them at the
    /// other end. A page that wakes up goes on with them before it has its place again, so they are
    /// not refused then.
    ///
    /// It never ends once the session is over: whoever waits here is stopped with the session. (If
    /// nothing will go out any more although it goes on, that is said.) And whoever takes down the
    /// fence of the whole page has to take down the worker's after it, which wakes those who wait.
    pub(super) async fn opens(&self, room: &Room) -> Result<(), Blocked> {
        let mut moves = self.0.outbox.moves();
        loop {
            match self.check_live(room) {
                Err(Blocked::Over) => {
                    self.check_room(room)?;
                    return std::future::pending().await;
                }
                Err(Blocked::Fenced | Blocked::Paused | Blocked::NotReady) => {
                    self.check_room(room)?;
                }
                checked => return checked,
            }
            moves.next().await;
        }
    }

    /// Whether something may go out in `room` now: for what is sent in the clear, or by the SDK in
    /// steps of its own.
    pub(super) fn check_live(&self, room: &Room) -> Result<(), Blocked> {
        self.check_session()?;
        self.check_room(room)
    }

    fn check_room(&self, room: &Room) -> Result<(), Blocked> {
        if room.state() == RoomState::Joined && !self.0.left.gone(room) {
            Ok(())
        } else {
            Err(Blocked::NotJoined)
        }
    }

    /// Before something is fetched or prepared that is to go out in `room`: whether that is in vain,
    /// as it could not go in the end. A pause may be over by then.
    pub(super) fn check_begin(&self, room: &Room) -> Result<(), Blocked> {
        match self.check_live(room) {
            Err(Blocked::Paused | Blocked::NotReady) => Ok(()),
            checked => checked,
        }
    }

    /// Right before a message goes out in `room`: whether it may, as soon as it is known for whom it
    /// is encrypted. That takes `limit` at most, and if it is not known by then the message goes all
    /// the same. The end of a pause is waited for as long, too (and the time for the rest begins
    /// after it), but if that does not come, nothing goes.
    ///
    /// Nothing may be awaited between this and the sending.
    pub(super) async fn before_direct(&self, room: &Room, limit: Duration) -> Result<(), Blocked> {
        self.before(room, limit, true).await
    }

    /// The same for what somebody waits for at the other end (a call that is declined): it does not
    /// wait for the room list.
    pub(super) async fn before_fast(&self, room: &Room, limit: Duration) -> Result<(), Blocked> {
        self.before(room, limit, false).await
    }

    async fn before(
        &self,
        room: &Room,
        limit: Duration,
        for_the_list: bool,
    ) -> Result<(), Blocked> {
        // For all pauses together.
        let mut patience = limit;
        loop {
            self.until_it_goes_on(room, &mut patience).await?;
            let learned = if may_be_encrypted(room) {
                self.learn_whom_it_is_for(room, limit, for_the_list).await
            } else {
                Ok(())
            };
            match (learned, self.check_live(room)) {
                // It began meanwhile, and may be over already. What was asked before it may be old when
                // it ends.
                (_, Err(Blocked::Paused | Blocked::NotReady)) | (Err(_), Ok(())) => {}
                (_, checked) => return checked,
            }
        }
    }

    /// Waits for the end of a pause, for as long as there is `patience`. (Also for whoever turns the
    /// queues: what is known of the session comes from there.)
    async fn until_it_goes_on(&self, room: &Room, patience: &mut Duration) -> Result<(), Blocked> {
        let mut moves = self.0.outbox.moves();
        loop {
            match self.check_live(room) {
                Err(Blocked::Paused | Blocked::NotReady) if !patience.is_zero() => {}
                checked => return checked,
            }
            let step = PAUSE_STEP.min(*patience);
            tokio::select! {
                () = moves.next() => {}
                () = rt::sleep(step) => *patience = patience.saturating_sub(step),
            }
        }
    }

    /// Ends when nothing may go out any more in this session, or for now, and says why. Also if that
    /// is over again by the time that anybody looks: what was under way is old then.
    async fn stops(&self) -> Blocked {
        let mut moves = self.0.outbox.moves();
        if let Err(why) = self.check_session() {
            return why;
        }
        let was_fenced = moves.shuts().await;
        let is_over = if was_fenced {
            Blocked::Fenced
        } else {
            Blocked::Paused
        };
        self.check_session().err().unwrap_or(is_over)
    }

    /// Finds out who is in `room` and with which devices, as far as it can be known within
    /// `limit`. Says why if that was cut short.
    async fn learn_whom_it_is_for(
        &self,
        room: &Room,
        limit: Duration,
        for_the_list: bool,
    ) -> Result<(), Blocked> {
        let until = Instant::now() + limit;
        // What this waits for may not take the time that the devices need.
        let long = limit.saturating_sub(late_devices::ANSWER.min(limit / 3));
        let is_known = async {
            // The computer may have slept, and this may be the first that happens since.
            let is_up = self.0.outbox.catches_up().await;
            if is_up && for_the_list {
                self.until_the_list_is_there(long).await;
            }
            is_up
        };
        let is_up = tokio::select! {
            // First: there may be nothing to wait for.
            biased;
            why = self.stops() => return Err(why),
            // (What takes too long is waited for no longer.)
            known = rt::timeout(long, is_known) => known.unwrap_or(true),
        };
        if !is_up {
            return Err(Blocked::NotReady);
        }
        // (It may be over since then.)
        self.check_session()?;
        let (number, blind) = {
            let session = self.0.outbox.session();
            let session = session.borrow();
            (session.list_no(), session.is_blind())
        };
        // Both at once, as for the queues.
        let for_members = late_devices::ANSWER.min(until.saturating_duration_since(Instant::now()));
        let (looked, asked) = futures::join!(
            self.see_to_the_members(room, number, blind, for_members),
            self.ask_for_devices(room, until),
        );
        looked.and(asked)
    }

    /// Waits until it is known again who is in which room, for as long as the queues wait for that
    /// and for `long` at most.
    async fn until_the_list_is_there(&self, long: Duration) {
        let mut session = self.0.outbox.session();
        let began = Instant::now();
        loop {
            let now = Instant::now();
            let until = session.borrow_and_update().waits_for_the_list(now, began);
            let Some(until) = until.map(|until| until.min(began + long)) else {
                return;
            };
            if until <= now {
                return;
            }
            tokio::select! {
                changed = session.changed() => if changed.is_err() {
                    // Nobody will say so. (Nothing goes out any more then either.)
                    return;
                },
                () = rt::until(Some(until)) => {}
            }
        }
    }

    /// Asks for the devices of the people in `room`, until `until` at the latest, unless the
    /// server told of them in this outage already. (Without an answer they are asked for again
    /// before the next message. But if the server was silent, nobody waits for it any more.) Says so if
    /// the write fence has cut that short: whoever wants to know has to ask again.
    async fn ask_for_devices(&self, room: &Room, until: Instant) -> Result<(), Blocked> {
        let session = self.0.outbox.session();
        let (outage, is_waited_for) = {
            let session = session.borrow();
            (session.outage(), session.waits_for_devices())
        };
        if !is_waited_for || self.with_told(outage, |rooms| rooms.contains(room.room_id())) {
            return Ok(());
        }
        let id = room.room_id().to_owned();
        match self.0.late_devices.ask_room(room, until).await {
            // (An answer to a question of before says nothing of the outage that began, or ended,
            // meanwhile.)
            Devices::Known if session.borrow().outage() == outage => {
                self.with_told(outage, |rooms| rooms.insert(id));
            }
            Devices::Silent => self.0.outbox.tell(Input::Devices {
                number: outage,
                rooms: vec![id],
                answer: Devices::Silent,
            }),
            Devices::Known | Devices::LeftOut | Devices::NoNetwork => {}
            Devices::Fenced => return Err(Blocked::Fenced),
        }
        Ok(())
    }

    /// The rooms of which the server told the devices in `outage`.
    fn with_told<T>(&self, outage: u64, look: impl FnOnce(&mut HashSet<OwnedRoomId>) -> T) -> T {
        let told = self.0.devices_told.lock();
        let mut told = told.unwrap_or_else(PoisonError::into_inner);
        if told.outage != outage {
            *told = Told {
                outage,
                rooms: HashSet::new(),
            };
        }
        look(&mut told.rooms)
    }

    /// Has `sending` go out, for `limit` at most, and gives it up when the write fence goes up. What
    /// is given up may have gone out all the same.
    pub(super) async fn send<T>(
        &self,
        limit: Duration,
        sending: impl Future<Output = T>,
    ) -> Result<T, GivenUp> {
        tokio::select! {
            // The fence first: what comes back after it went up is no longer to be written down.
            biased;
            () = self.0.outbox.until_fenced() => Err(GivenUp::Fenced),
            sent = rt::timeout(limit, sending) => sent.map_err(|_| GivenUp::TimedOut),
        }
    }

    /// What `begins` a question whose answer the SDK writes down, for somebody who cannot wait for the
    /// end of the write fence, as the worker's loop, or who can ask again: while the fence is up it is
    /// given up. If that is down again already, as after a page was frozen, it begins anew.
    pub(super) async fn unless_fenced<O: Future>(
        &self,
        begins: impl Fn() -> O,
    ) -> Result<O::Output, Blocked> {
        loop {
            tokio::select! {
                // The fence first, as in [`Door::send`].
                biased;
                () = self.0.outbox.until_fenced() => {}
                ended = begins() => return Ok(ended),
            }
            if self.0.outbox.is_fenced() {
                return Err(Blocked::Fenced);
            }
        }
    }

    /// Whether the write fence is up.
    pub(super) fn is_fenced(&self) -> bool {
        self.0.outbox.is_fenced()
    }

    /// Ends when it is down, maybe at once.
    pub(super) async fn while_fenced(&self) {
        self.0.outbox.while_fenced().await;
    }
}
