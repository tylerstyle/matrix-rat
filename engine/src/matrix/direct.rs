//! What goes out past the send queue, and the one place where it asks before it does.
//!
//! What the user writes goes into the SDK's send queue, which keeps it until it has gone out, tries
//! again, and is started and stopped as the connection comes and goes (`lanes`, `send_retry`). Some
//! things go to the server directly instead, because somebody waits for the answer or because the
//! queue has no place for them: a forwarded message, the end of a poll, what an agent sends
//! (`agent`), declining a call, the request to verify somebody in a chat, and taking a reaction
//! back. Nothing holds those back by itself. So right before they are sent, after all that had to be
//! fetched or prepared for them, they ask the [`Door`]:
//!
//! - whether they may go out at all ([`Blocked`]): not once the session has ended, nor while the
//!   page is paused or another one has its place (the write fence, see `fence`), nor into a room
//!   that the user has left;
//! - whether it is known for whom they are encrypted. After a start or an outage somebody may have
//!   come or gone, or logged in on a new device, and what goes out before that is heard can never
//!   be read there. The door waits for the room list and asks for what may be missing
//!   (`late_members`, `late_devices`), for a while: a message that goes out late, or not at all, is
//!   worse than one that a new device cannot read.
//!
//! And they are sent through [`Door::send`], which gives them up when the fence goes up: the page
//! that has the place now would find its stores written to by this one.
//!
//! What the user is told if it fails, and what a second try needs then, is in `tries`. Whether a room
//! is encrypted has to be known before all that, and is asked behind the door, too (`encrypted`). So
//! is who is in it, for whoever wants to know (`members`).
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
//! - The devices of the people in a room are asked for once as an outage of the sync begins, once
//!   as it ends and once after each start of the sync meanwhile ([`Session::outage`]), not for each
//!   message.
//! - For a reaction the door does not ask whether it has gone out yet: while nothing may go out, one
//!   that waits in the send queue still is not taken back either.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::{Room, RoomState};
use matrix_sdk_ui::RoomListService;
use tokio::sync::watch;

use super::Unfenced;
use super::late_devices::{self, LateDevices};
use super::late_members::{self, LateMembers, may_be_encrypted};
use super::left::LeftRooms;
use super::requests;
use crate::rt;
use crate::time::Instant;

mod encrypted;
mod members;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
mod tries;

pub(super) use encrypted::Unsaid;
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
    /// Another page has the place of this one, or is about to.
    Fenced,
    /// The page is paused, and has not gone on in time.
    Paused,
    /// The user is not in the room any more.
    NotJoined,
}

/// For the user, behind what could not be done.
impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Over => "the session has ended",
            Self::Fenced => "another tab is in use",
            Self::Paused => "this tab is paused",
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

/// What the session loop tells of the session.
#[derive(Clone, Copy)]
struct Session {
    over: bool,
    paused: bool,
    /// Whether the sync has answers: see [`super::sync_retry::Retry::is_through`].
    through: bool,
    /// How often the sync was started again.
    starts: u64,
    /// Goes up as an outage of the sync begins and as it ends, after a pause, and with every start of
    /// the sync: whatever was asked for before that may be out of date. The start of the session is
    /// an outage, too.
    outage: u64,
    /// When an outage last began or ended. The room list is out of date from then on, until the
    /// next answer or the one after it. (A start of the sync within an outage does not count here:
    /// if the sync alone is down for hours, not every start of it may hold up messages.)
    since: Instant,
}

impl Session {
    fn new() -> Self {
        Self {
            over: false,
            paused: false,
            through: false,
            starts: 0,
            outage: 0,
            since: Instant::now(),
        }
    }

    fn outage_begins_or_ends(&mut self) {
        self.outage += 1;
        self.since = Instant::now();
    }

    fn goes_on(&self) -> bool {
        !self.over && !self.paused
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
    session: watch::Sender<Session>,
    fence: Unfenced,
    left: LeftRooms,
    /// The room list, and how long it is waited for once it is out of date: all that goes out
    /// waits for the same time, so that a long outage of the sync alone does not hold up each
    /// message in it.
    list: Option<(Arc<RoomListService>, Duration)>,
    late_members: LateMembers,
    late_devices: LateDevices,
    devices_told: Mutex<Told>,
}

/// The door of a session that never pauses and knows everybody: for what is used without a
/// session.
impl Default for Door {
    fn default() -> Self {
        Self::new(
            None,
            LateMembers::default(),
            LateDevices::default(),
            LeftRooms::default(),
            Unfenced::never(),
        )
    }
}

impl Door {
    /// Open, and looks at the lists of members that `late_members` knows of.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn that_looks_at(late_members: LateMembers) -> Self {
        let left = LeftRooms::default();
        Self::new(
            None,
            late_members,
            LateDevices::default(),
            left,
            Unfenced::never(),
        )
    }

    /// Open for every room but those that were `left`.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn knowing(left: LeftRooms) -> Self {
        Self::new(
            None,
            LateMembers::default(),
            LateDevices::default(),
            left,
            Unfenced::never(),
        )
    }

    /// Open as long as this `fence` is down.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn behind(fence: &watch::Sender<bool>) -> Self {
        Self::new(
            None,
            LateMembers::default(),
            LateDevices::default(),
            LeftRooms::default(),
            Unfenced::of(fence),
        )
    }

    /// For a session with this room `list`, begun now, which is waited for so long.
    pub(super) fn new(
        list: Option<(Arc<RoomListService>, Duration)>,
        late_members: LateMembers,
        late_devices: LateDevices,
        left: LeftRooms,
        fence: Unfenced,
    ) -> Self {
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; the room list holds JS handles that are not Send, while natively the door is shared between tasks"
            )
        )]
        Self(Arc::new(Inner {
            session: watch::Sender::new(Session::new()),
            fence,
            left,
            list,
            late_members,
            late_devices,
            devices_told: Mutex::default(),
        }))
    }

    /// Whether the sync is `through` to the server ([`super::sync_retry::Retry::is_through`]), and
    /// how often it was started again. (Told at every turn of the session loop.)
    pub(super) fn sync_is(&self, through: bool, starts: u64) {
        self.0.session.send_if_modified(|session| {
            let (changes, started) = (session.through != through, session.starts != starts);
            (session.through, session.starts) = (through, starts);
            if changes {
                session.outage_begins_or_ends();
            } else if started {
                session.outage += 1;
            }
            changes || started
        });
    }

    /// The session is paused: what asks from now on waits.
    pub(super) fn pause(&self) {
        self.0.session.send_modify(|session| session.paused = true);
    }

    /// The session goes on after a pause, of which nobody knows how long it was. That is an outage
    /// as well, and begins with the start of the sync that is the last of these `starts`.
    pub(super) fn resume(&self, starts: u64) {
        self.0.session.send_modify(|session| {
            session.paused = false;
            (session.through, session.starts) = (false, starts);
            session.outage_begins_or_ends();
        });
    }

    /// The session has ended: nothing goes out any more.
    pub(super) fn end(&self) {
        self.0.session.send_modify(|session| session.over = true);
    }

    /// Whether something may go out in this session now.
    pub(super) fn check_session(&self) -> Result<(), Blocked> {
        let session = *self.0.session.borrow();
        if session.over {
            Err(Blocked::Over)
        } else if self.is_fenced() {
            Err(Blocked::Fenced)
        } else if session.paused {
            Err(Blocked::Paused)
        } else {
            Ok(())
        }
    }

    fn is_fenced(&self) -> bool {
        self.0.late_members.is_fenced() || self.0.fence.is_up()
    }

    /// Ends when something may go out in this session, at once or whenever that is, or says that the
    /// user is not in `room`: at once, or after the wait if they left it meanwhile. This is for the
    /// bytes of a big file: much has been done for them by then, and nobody waits for them at the
    /// other end. A page that wakes up goes on with them before it has its place again, so they are
    /// not refused then.
    ///
    /// It never ends once the session is over: whoever waits here is stopped with the session. And
    /// it relies on [`Unfenced`] for the end of the fence: whoever takes down the fence of the whole
    /// page takes down the worker's after it, which wakes those who wait.
    pub(super) async fn opens(&self, room: &Room) -> Result<(), Blocked> {
        self.check_room(room)?;
        let mut session = self.0.session.subscribe();
        // (An error would mean that the door is gone, which this holds.)
        while session.wait_for(Session::goes_on).await.is_ok() && self.is_fenced() {
            let fence = self.0.fence.clone();
            fence.while_fenced(|| self.is_fenced()).await;
        }
        self.check_room(room)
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
            Err(Blocked::Paused) => Ok(()),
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
            if may_be_encrypted(room) {
                self.learn_whom_it_is_for(room, limit, for_the_list).await;
            }
            match self.check_live(room) {
                // It began meanwhile. What was asked before it may be old when it ends.
                Err(Blocked::Paused) => {}
                checked => return checked,
            }
        }
    }

    /// Waits for the end of a pause, for as long as there is `patience`.
    async fn until_it_goes_on(&self, room: &Room, patience: &mut Duration) -> Result<(), Blocked> {
        let mut session = self.0.session.subscribe();
        loop {
            session.mark_unchanged();
            match self.check_live(room) {
                Err(Blocked::Paused) if !patience.is_zero() => {}
                checked => return checked,
            }
            let step = PAUSE_STEP.min(*patience);
            tokio::select! {
                _ = session.changed() => {}
                () = self.0.fence.clone().goes_up() => {}
                () = rt::sleep(step) => *patience = patience.saturating_sub(step),
            }
        }
    }

    /// Ends when nothing may go out any more in this session, or for now.
    async fn stops(&self) {
        let mut session = self.0.session.subscribe();
        tokio::select! {
            _ = session.wait_for(|session| !session.goes_on()) => {}
            () = self.0.fence.clone().goes_up() => {}
        }
    }

    /// Finds out who is in `room` and with which devices, as far as it can be known within
    /// `limit`.
    async fn learn_whom_it_is_for(&self, room: &Room, limit: Duration, for_the_list: bool) {
        let until = Instant::now() + limit;
        if for_the_list {
            // A list that does not come may not take the time that the devices need.
            let for_devices = late_devices::ANSWER.min(limit / 3);
            tokio::select! {
                // First: there may be no list to wait for.
                biased;
                () = self.stops() => return,
                () = self.until_the_list_is_there(limit.saturating_sub(for_devices)) => {}
            }
        }
        self.0.late_members.look(room).await;
        if self.check_session().is_ok() {
            self.ask_for_devices(room, until).await;
        }
    }

    /// Waits until the room list is up to date, for `long` at most.
    async fn until_the_list_is_there(&self, long: Duration) {
        if let Some((list, patience)) = &self.0.list {
            let until = self.0.session.borrow().since + *patience;
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                late_members::list_is_up_to_date(list, left.min(long)).await;
            }
        }
    }

    /// Asks for the devices of the people in `room`, until `until` at the latest, unless the
    /// server told of them in this outage already. (Without an answer they are asked for again
    /// before the next message.)
    async fn ask_for_devices(&self, room: &Room, until: Instant) {
        let outage = self.0.session.borrow().outage;
        if self.with_told(outage, |rooms| rooms.contains(room.room_id())) {
            return;
        }
        if self.0.late_devices.ask_room(room, until).await {
            // (An answer to a question of before says nothing of the outage that began, or ended,
            // meanwhile.)
            if self.0.session.borrow().outage == outage {
                self.with_told(outage, |rooms| rooms.insert(room.room_id().to_owned()));
            }
        }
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
            () = self.0.fence.clone().goes_up() => Err(GivenUp::Fenced),
            sent = rt::timeout(limit, sending) => sent.map_err(|_| GivenUp::TimedOut),
        }
    }
}
