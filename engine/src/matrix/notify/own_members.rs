//! In which rooms the account's own membership is known, and the fetching of the members where it
//! is not: without it the SDK applies no notification rules ([`OwnMembers`]). It checks the store
//! for the rooms of the list, a few at a time, asks the server where nothing is known, and names
//! the rooms in which messages came too early for the rules.
//!
//! How many of those messages are still unread is counted in `late_counts.rs`, and what of them is
//! still news is announced by the `Announcer` in `notify.rs`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId};
use matrix_sdk::sync::RoomUpdates;
use matrix_sdk::{Client, Room};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, watch};

use super::late_counts::{Late, LateCountOutcome, LateCounts, LateStamp, counted, is_message};
use super::{Announcer, ReadHere, Told};
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::safety::IgnoredSet;
use crate::rt;
use crate::time::Instant;

/// Names the rooms in which somebody wrote a message that the SDK took in without
/// notification rules, one at least for each answer that has such a message: it applies none
/// while our own membership is not known. (Of an answer missed here, a room is not named: it
/// is counted and announced only if its members are fetched by [`OwnMembers`].)
async fn name_rooms_without_rules(
    own: OwnedUserId,
    mut updates: broadcast::Receiver<RoomUpdates>,
    rooms: mpsc::UnboundedSender<OwnedRoomId>,
) {
    loop {
        let updates = match updates.recv().await {
            Ok(updates) => updates,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        for (id, update) in updates.joined {
            let mut events = update.timeline.events.iter();
            if events.any(|event| came_without_rules(event, &own)) && rooms.send(id).is_err() {
                return;
            }
        }
    }
}

/// Whether `event`, as an answer of the server brought it, is a message of somebody else that
/// the SDK applied no rules to. (To one that cannot be read it applies none either, wherever it
/// comes.)
fn came_without_rules(event: &TimelineEvent, own: &UserId) -> bool {
    event.push_actions().is_none()
        && is_message(event.raw())
        && event
            .raw()
            .deserialize()
            .is_ok_and(|event| event.sender() != own)
}

/// Resolves once the whole list of `room`'s members is there, whoever asked for it (`false`:
/// nobody will ever tell, or we are no longer in the room).
async fn members_came(room: Room) -> bool {
    let mut changes = room.subscribe_info();
    while !room.are_members_synced() {
        if room.state() != matrix_sdk::RoomState::Joined || changes.next().await.is_none() {
            return false;
        }
    }
    true
}

/// The next room that is named.
async fn next_named(
    named: &mut Option<mpsc::UnboundedReceiver<OwnedRoomId>>,
) -> Option<OwnedRoomId> {
    named.as_mut()?.recv().await
}

/// One task that [`OwnMembers`] started for a room; its answer comes with this.
struct Task {
    room_id: OwnedRoomId,
    number: u64,
}

/// The rooms that a task of one kind runs for, each with the number of that task. A room we are
/// no longer in is taken out. If we join it again, a task from before can still answer, and
/// another one can run for the room by then: the number tells them apart.
#[derive(Default)]
struct Running {
    rooms: HashMap<OwnedRoomId, u64>,
    /// How many were started.
    started: u64,
}

impl Running {
    fn start(&mut self, room_id: OwnedRoomId) -> Task {
        self.started += 1;
        self.rooms.insert(room_id.clone(), self.started);
        Task {
            room_id,
            number: self.started,
        }
    }

    /// Takes note that `task` has answered: `false` if that is not of interest any more, as we
    /// were out of the room since it was started.
    fn ended(&mut self, task: &Task) -> bool {
        let runs = self.rooms.get(&task.room_id) == Some(&task.number);
        if runs {
            self.rooms.remove(&task.room_id);
        }
        runs
    }
}

/// Notification rules can only be applied in a room where our own membership is
/// known locally. Servers normally send it along with the room; some do not (Continuwuity
/// 26.11 ignores sliding sync's `$ME`), and then neither notifications nor notification
/// counts work there. This fetches the member list of such rooms, once per room, a few
/// at a time. Dropping it stops the fetches.
///
/// What came with such a room before the fetch ended (a new room's first answer, a room's
/// newest message right after logging in) the SDK took in without rules, and it counts
/// that as messages that neither notify nor mention us, for good.
/// [`Self::compute_late_counts`] applies the rules to what of it is still unread, and an
/// [`Announcer`] announces what is still news.
///
/// Somebody else can have the members fetched first: whoever opens the room or looks at a
/// person in it. So the rooms with such messages are named as they come
/// ([`name_rooms_without_rules`]), and each is seen to once our membership is known there,
/// however that came about ([`Self::see_to_unruled`]).
///
/// The SDK's store gives such messages back with empty rules, which cannot be told from
/// rules that matched nothing, and the SDK reloads a room from there whenever nobody looks
/// at it any more, as after fetching back to what was read last. In these rooms the rules
/// are therefore applied to both kinds, and what the SDK counted but holds no longer is
/// loaded again ([`Self::counted_events`]). After a restart they are rooms like any other:
/// one still unread then is counted as the SDK counts it.
///
/// All of this is remembered of joined rooms only ([`Self::forget_left`]).
#[derive(Default)]
pub struct OwnMembers {
    tried: HashSet<OwnedRoomId>,
    /// Rooms where our membership is known; nothing to do there.
    fine: HashSet<OwnedRoomId>,
    /// Rooms whose local membership check is currently running in [`Self::checks`].
    checking: Running,
    /// Rooms whose local membership check panicked; held in cooldown so a broken store
    /// entry cannot spin in a tight respawn loop.
    failed_checks: HashMap<OwnedRoomId, Instant>,
    /// Total panic count per room; once a room hits [`Self::MAX_CHECK_PANICS`] it moves
    /// permanently to [`Self::tried`] instead of panicking every 5 minutes all day.
    panic_counts: HashMap<OwnedRoomId, u8>,
    /// Rooms whose local check found no own membership and are waiting for a fetch slot
    /// in [`Self::fetches`].
    missing: HashSet<OwnedRoomId>,
    /// Local store checks (`get_member_no_sync`) off the session loop so startup never
    /// blocks the room list or opening a room. Each answers whether our membership is known,
    /// or `None` if it panicked.
    checks: rt::JoinSet<(Task, Option<bool>)>,
    /// Rooms whose members are being fetched in [`Self::fetches`].
    fetching: Running,
    /// Each fetch answers whether its room has unread messages, or `None` if it failed.
    fetches: rt::JoinSet<(Task, Option<bool>)>,
    /// Rooms whose membership was fetched, where unread messages may be without rules,
    /// each with what the rules make of such messages, worked out once. A room goes once
    /// nothing such can be left (see [`Self::cached_late_counts`]).
    late: HashMap<OwnedRoomId, HashMap<OwnedEventId, Late>>,
    /// Precomputed counts for rooms in [`Self::late`], read synchronously by `summarize()`
    /// without awaiting the event cache on the session loop.
    late_cached: HashMap<OwnedRoomId, LateCounts>,
    /// What was already computed from or is in flight per room in [`Self::late`], avoiding
    /// redundant event-cache reads when nothing changed.
    late_stamp: HashMap<OwnedRoomId, LateStamp>,
    /// Rooms whose late counts are currently being computed in [`Self::late_tasks`].
    late_counting: Running,
    /// Background event-cache reads for late counts (`None`: it panicked).
    late_tasks: rt::JoinSet<(Task, Option<LateCountOutcome>)>,
    /// Tells the [`Announcer`] of a room whose members came (nobody in most tests).
    announce: Option<mpsc::UnboundedSender<OwnedRoomId>>,
    /// The rooms that [`name_rooms_without_rules`] names (nobody does in most tests).
    named: Option<mpsc::UnboundedReceiver<OwnedRoomId>>,
    /// Those of them that are not seen to yet, [`Self::MOST`] of them.
    unruled: HashSet<OwnedRoomId>,
    /// Rooms in [`Self::unruled`] that [`Self::lists`] waits for.
    awaited: Running,
    /// Each waits for the member list of one room, and answers whether it came
    /// ([`members_came`]).
    lists: rt::JoinSet<(Task, bool)>,
    /// Knows a room before the room list does.
    client: Option<Client>,
    /// The lists are loaded behind it.
    door: Door,
    /// The announcer, and who names the rooms: they end with this.
    _tasks: rt::JoinSet<()>,
}

impl OwnMembers {
    const AT_ONCE: usize = 2;

    /// How long one fetch of a room's members (of `AT_ONCE` at a time) may take in all.
    const FETCH_BUDGET: Duration = Duration::from_secs(120);

    /// Bounded concurrent local store checks so a large account neither blocks startup
    /// nor floods the store with hundreds of reads at once.
    const CHECKS_AT_ONCE: usize = 4;

    /// A safety net for odd servers, not a crawler: after this many rooms it stops.
    const MOST: usize = 500;

    /// Cooldown after a local membership check panics so a broken store entry never
    /// respawns in a tight 100% CPU loop.
    const PANIC_COOLDOWN: Duration = Duration::from_secs(5 * 60);

    /// After this many panics on the same room's check, stop retrying it for the session.
    const MAX_CHECK_PANICS: u8 = 3;

    /// To be made before the sync is started: what comes earlier is not heard of here.
    pub(in crate::matrix) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: LeftRooms,
        read_here: ReadHere,
        told: Told,
        door: Door,
    ) -> Self {
        let (announce, rooms) = mpsc::unbounded_channel();
        let (name, named) = mpsc::unbounded_channel();
        let mut tasks = rt::JoinSet::new();
        if let Some(own) = client.user_id().map(ToOwned::to_owned) {
            let updates = client.subscribe_to_all_room_updates();
            tasks.spawn(name_rooms_without_rules(own, updates, name));
        }
        let announcer = Announcer {
            client: client.clone(),
            events,
            ignored,
            left,
            read_here,
            told,
        };
        if let Some(changes) = crate::matrix::cache::changes(&announcer.client) {
            tasks.spawn(announcer.run(rooms, changes));
        }
        Self {
            announce: Some(announce),
            named: Some(named),
            client: Some(client),
            door,
            _tasks: tasks,
            ..Self::default()
        }
    }

    /// One room's members, asked of the server within `budget`: it holds one of
    /// `AT_ONCE` slots, and a server that asks for minutes of patience (or, in the
    /// browser, one that never answers) holds it no longer. The list of a big room is a
    /// big answer, so not `requests::STEP`. Answers whether the room has unread messages.
    /// Cut short by the write fence, it asks again after that: nobody else does.
    pub(super) async fn fetch(room: Room, door: Door, budget: Duration) -> Option<bool> {
        match door.load_members_whenever(&room, budget).await {
            Ok(()) => Some(room.num_unread_messages() > 0),
            Err(unsaid) => {
                tracing::debug!(
                    why = %unsaid.why(),
                    "could not fetch members for notifications"
                );
                None
            }
        }
    }

    /// Resolves when one of the running checks, fetches, or late-count tasks ends, or a room
    /// is to be seen to ([`Self::see_to_unruled`]), so the next rooms can start without
    /// waiting for the room list to change: `true` when a fetch went through in a room with
    /// unread messages or a background late-count task changed a room's cached counts. Never
    /// resolves while idle. [`Self::ensure`] is to follow.
    pub async fn finished(&mut self) -> bool {
        tokio::select! {
            room_id = next_named(&mut self.named), if self.named.is_some() => {
                match room_id {
                    Some(room_id) => self.is_unruled(room_id),
                    // Nobody names any more.
                    None => self.named = None,
                }
                false
            }
            Some(ended) = self.lists.join_next(), if !self.lists.is_empty() => {
                self.took_list(ended);
                false
            }
            ended = self.fetches.join_next(), if !self.fetches.is_empty() => {
                self.took_fetch(ended)
            }
            ended = self.checks.join_next(), if !self.checks.is_empty() => {
                self.took_check(ended);
                false
            }
            ended = self.late_tasks.join_next(), if !self.late_tasks.is_empty() => {
                self.took_late(ended)
            }
            else => std::future::pending().await,
        }
    }

    /// Takes note of a room that was named. (Of one too many the messages are still counted and
    /// announced if its members are fetched here.)
    fn is_unruled(&mut self, room_id: OwnedRoomId) {
        if self.unruled.len() < Self::MOST {
            self.unruled.insert(room_id);
        }
    }

    /// Takes note of a wait for a room's member list that ended. If the list came, we are in it.
    /// If not, it never will: the room is given up.
    fn took_list<E>(&mut self, ended: Result<(Task, bool), E>) {
        let Ok((task, came)) = ended else {
            return;
        };
        if !self.awaited.ended(&task) {
            return;
        }
        if came {
            self.fine.insert(task.room_id);
        } else {
            self.unruled.remove(&task.room_id);
        }
    }

    /// What is remembered of a room goes when we are no longer in it: joined again, it is a new
    /// one. With the room, or with an invitation to it, the SDK forgets that we were a member.
    fn forget_left(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
        left: &LeftRooms,
    ) {
        let is_in = |room: &Room| room.state() == matrix_sdk::RoomState::Joined && !left.gone(room);
        let joined: HashSet<&RoomId> = rooms
            .iter()
            .filter(|room| is_in(room))
            .map(|room| room.room_id())
            .collect();
        let stays = |id: &OwnedRoomId| joined.contains(&**id);
        // One that came just now can be named before it is in the list.
        let client = self.client.as_ref();
        let known = |id: &OwnedRoomId| client.and_then(|client| client.get_room(id));
        self.unruled
            .retain(|id| stays(id) || known(id).is_some_and(|room| is_in(&room)));
        self.fine.retain(stays);
        self.tried.retain(stays);
        self.missing.retain(stays);
        self.awaited.rooms.retain(|id, _| stays(id));
        self.checking.rooms.retain(|id, _| stays(id));
        self.fetching.rooms.retain(|id, _| stays(id));
        self.late_counting.rooms.retain(|id, _| stays(id));
        self.failed_checks.retain(|id, _| stays(id));
        self.panic_counts.retain(|id, _| stays(id));
        self.late.retain(|id, _| stays(id));
        self.late_cached.retain(|id, _| stays(id));
        self.late_stamp.retain(|id, _| stays(id));
    }

    /// Our membership in a room is known now: what came there before is counted and announced
    /// from now on.
    fn members_are_known(&mut self, room_id: OwnedRoomId) {
        self.fine.insert(room_id.clone());
        self.unruled.remove(&room_id);
        self.late.entry(room_id.clone()).or_default();
        self.late_stamp.remove(&room_id);
        if let Some(announce) = &self.announce {
            // (Each once as a rule: see `Self::unruled`, `Self::tried`.)
            let _ = announce.send(room_id);
        }
    }

    /// Sees to the rooms where a message came without rules, in those where our membership is
    /// known by now: from a check, or from the whole member list, whoever asked for it. The
    /// list of the others is waited for, also where our own fetch of it failed. Whether one of
    /// them has unread messages.
    fn see_to_unruled(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
    ) -> bool {
        if self.unruled.is_empty() {
            return false;
        }
        let mut unread = false;
        for room in rooms {
            let id = room.room_id();
            if !self.unruled.contains(id) {
                continue;
            }
            if room.is_space() {
                self.unruled.remove(id);
            } else if self.fine.contains(id) || room.are_members_synced() {
                unread |= room.num_unread_messages() > 0;
                self.members_are_known(id.to_owned());
            } else if self.awaited.rooms.len() < Self::MOST && !self.awaited.rooms.contains_key(id)
            {
                let task = self.awaited.start(id.to_owned());
                let room = Room::clone(room);
                self.lists.spawn(async move {
                    let came = crate::crash::catch_unwind_future(members_came(room)).await;
                    (task, came.unwrap_or(false))
                });
            }
        }
        unread
    }

    /// Takes note of a fetch that ended; `true` as for [`Self::finished`].
    fn took_fetch<E>(&mut self, ended: Option<Result<(Task, Option<bool>), E>>) -> bool {
        let Some(Ok((task, unread))) = ended else {
            return false;
        };
        let (true, Some(unread)) = (self.fetching.ended(&task), unread) else {
            return false;
        };
        self.members_are_known(task.room_id);
        unread
    }

    /// Applies one completed background late-count task; returns `true` when cached counts
    /// changed so `summarize()` should re-emit the room list.
    fn took_late<E>(&mut self, ended: Option<Result<(Task, Option<LateCountOutcome>), E>>) -> bool {
        let Some(Ok((task, outcome))) = ended else {
            return false;
        };
        let (true, Some(outcome)) = (self.late_counting.ended(&task), outcome) else {
            return false;
        };
        if outcome.done {
            self.late.remove(&task.room_id);
            self.late_stamp.remove(&task.room_id);
            let prev = self.late_cached.remove(&task.room_id);
            return prev.is_some_and(|prev| prev.late != (0, 0));
        }
        let Some(known) = self.late.get_mut(&task.room_id) else {
            return false;
        };
        *known = outcome.known;
        let prev = self
            .late_cached
            .insert(task.room_id, outcome.counts)
            .unwrap_or_default();
        prev != outcome.counts
    }

    /// Records a room whose local check panicked, keeping `failed_checks` bounded by
    /// [`Self::MOST`] and moving permanently panicking rooms to [`Self::tried`] after
    /// [`Self::MAX_CHECK_PANICS`].
    fn mark_check_panicked(&mut self, room_id: OwnedRoomId, now: Instant) {
        let count = self
            .panic_counts
            .entry(room_id.clone())
            .and_modify(|n| *n = n.saturating_add(1))
            .or_insert(1);
        if *count >= Self::MAX_CHECK_PANICS {
            self.failed_checks.remove(&room_id);
            self.panic_counts.remove(&room_id);
            self.tried.insert(room_id);
            return;
        }
        if self.failed_checks.len() < Self::MOST || self.failed_checks.contains_key(&room_id) {
            self.failed_checks.insert(room_id, now);
        } else {
            self.panic_counts.remove(&room_id);
            self.tried.insert(room_id);
        }
    }

    /// Spawns one local own-membership check wrapped in `catch_unwind_future` so a panic
    /// backs off the room cleanly without touching the worker panic slot.
    fn spawn_check<F>(&mut self, id: OwnedRoomId, check: F)
    where
        F: std::future::Future<Output = bool> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let task = self.checking.start(id);
        self.checks.spawn(async move {
            let known = crate::crash::catch_unwind_future(check).await.ok();
            if known.is_none() {
                tracing::warn!("own-member check panicked; backing off room");
            }
            (task, known)
        });
    }

    /// Takes note of a local membership check that ended: known rooms move straight to
    /// [`Self::fine`] without counting against [`Self::MOST`] or asking for a recount;
    /// missing ones queue for a fetch in [`Self::ensure`]; panicked ones enter cooldown.
    fn took_check<E>(&mut self, ended: Option<Result<(Task, Option<bool>), E>>) {
        let Some(Ok((task, known))) = ended else {
            return;
        };
        if !self.checking.ended(&task) {
            return;
        }
        let room_id = task.room_id;
        match known {
            Some(true) => {
                self.fine.insert(room_id);
            }
            Some(false) if !self.tried.contains(&room_id) && !self.fine.contains(&room_id) => {
                self.missing.insert(room_id);
            }
            Some(false) => {}
            None => self.mark_check_panicked(room_id, Instant::now()),
        }
    }

    /// Returns the last precomputed `(notifications, mentions)` among `room`'s unread
    /// messages that arrived before our membership was known. Pure in-memory lookup so
    /// `summarize()` never awaits SQLite or event-cache reads on the hot session loop.
    pub fn cached_late_counts(&self, room: &Room) -> (u64, u64) {
        if room.num_unread_messages() == 0 {
            return (0, 0);
        }
        self.late_cached
            .get(room.room_id())
            .map(|counts| counts.to_add(counted(room)))
            .unwrap_or_default()
    }

    /// Spawns bounded background tasks to refresh late counts for rooms in [`Self::late`]
    /// whose unread count or read receipt changed.
    fn refresh_late(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
    ) {
        if self.late.is_empty() {
            return;
        }
        if self.late_tasks.is_empty() {
            self.late_counting.rooms.clear();
        }
        for room in rooms {
            let id = room.room_id();
            if !self.late.contains_key(id) {
                continue;
            }
            let unread = room.num_unread_messages();
            if unread == 0 {
                self.late_cached.remove(id);
                self.late_stamp.remove(id);
                continue;
            }
            let stamp: LateStamp = (
                unread,
                counted(room),
                room.read_receipts()
                    .latest_active
                    .map(|receipt| receipt.event_id),
            );
            if self.late_stamp.get(id) == Some(&stamp) || self.late_counting.rooms.contains_key(id)
            {
                continue;
            }
            if self.late_tasks.len() >= Self::CHECKS_AT_ONCE {
                break;
            }
            let known = self.late.get(id).cloned().unwrap_or_default();
            self.late_stamp.insert(id.to_owned(), stamp);
            let task = self.late_counting.start(id.to_owned());
            let room: Room = (**room).clone();
            self.late_tasks.spawn(async move {
                let work = Self::compute_late_counts(room, known);
                let outcome = crate::crash::catch_unwind_future(work).await.ok();
                if outcome.is_none() {
                    tracing::warn!("own-member late-count task panicked");
                }
                (task, outcome)
            });
        }
    }

    /// Starts bounded local checks and server fetches for rooms that need them, and
    /// takes note of those that ended meanwhile: `true` as for [`Self::finished`], for
    /// any fetch that went through in a room with unread messages. Never awaits store I/O
    /// on the session loop.
    pub fn ensure(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
        left: &LeftRooms,
    ) -> bool {
        let mut recount = false;
        while let Some(ended) = self.fetches.try_join_next() {
            recount |= self.took_fetch(Some(ended));
        }
        while let Some(ended) = self.checks.try_join_next() {
            self.took_check(Some(ended));
        }
        while let Some(ended) = self.late_tasks.try_join_next() {
            recount |= self.took_late(Some(ended));
        }
        while let Some(ended) = self.lists.try_join_next() {
            self.took_list(ended);
        }
        while let Some(room_id) = self.named.as_mut().and_then(|named| named.try_recv().ok()) {
            self.is_unruled(room_id);
        }
        self.forget_left(rooms, left);
        recount |= self.see_to_unruled(rooms);
        self.refresh_late(rooms);
        let now = Instant::now();
        self.failed_checks
            .retain(|_, at| now.saturating_duration_since(*at) < Self::PANIC_COOLDOWN);
        if self.checks.is_empty() && !self.checking.rooms.is_empty() {
            // Belt-and-suspenders: the check of any room left in `checking` after `checks`
            // emptied died without an answer (e.g. panic during drop); back it off
            // rather than immediately respawning it forever.
            let stale: Vec<OwnedRoomId> = self.checking.rooms.drain().map(|(id, _)| id).collect();
            for id in stale {
                self.mark_check_panicked(id, now);
            }
        }
        // Promote checked rooms missing our membership into fetches first, dropping any
        // room that left or vanished from the list so it cannot stall future checks.
        if !self.missing.is_empty() {
            let mut remaining = HashSet::new();
            for room in rooms {
                let id = room.room_id();
                if !self.missing.contains(id) {
                    continue;
                }
                if room.state() != matrix_sdk::RoomState::Joined
                    || left.gone(room)
                    || room.is_space()
                    || self.tried.contains(id)
                    || self.fine.contains(id)
                {
                    continue;
                }
                if self.fetches.len() < Self::AT_ONCE && self.tried.len() < Self::MOST {
                    self.tried.insert(id.to_owned());
                    let task = self.fetching.start(id.to_owned());
                    let (room, door) = (Room::clone(room), self.door.clone());
                    self.fetches.spawn(async move {
                        let work = Self::fetch(room, door, Self::FETCH_BUDGET);
                        let unread = crate::crash::catch_unwind_future(work).await;
                        if unread.is_err() {
                            tracing::warn!("own-member fetch panicked");
                        }
                        (task, unread.ok().flatten())
                    });
                } else {
                    remaining.insert(id.to_owned());
                }
            }
            self.missing = remaining;
        }
        if self.fetches.len() >= Self::AT_ONCE
            || self.missing.len() >= Self::AT_ONCE
            || self.tried.len() >= Self::MOST
        {
            return recount;
        }
        for room in rooms {
            if self.checks.len() >= Self::CHECKS_AT_ONCE {
                return recount;
            }
            // A room left here can look joined (see `super::left`): its members are
            // none of our business any more, and asking would only fail.
            if room.state() != matrix_sdk::RoomState::Joined
                || left.gone(room)
                || room.is_space()
                || self.tried.contains(room.room_id())
                || self.fine.contains(room.room_id())
                || self.checking.rooms.contains_key(room.room_id())
                || self.missing.contains(room.room_id())
                || self.failed_checks.contains_key(room.room_id())
            {
                continue;
            }
            // Only rooms whose check finds no own member count against `MOST` (when
            // promoted to a fetch above).
            let id = room.room_id().to_owned();
            let room = room.clone();
            self.spawn_check(id, async move {
                matches!(
                    room.get_member_no_sync(room.own_user_id()).await,
                    Ok(Some(_))
                )
            });
        }
        recount
    }
}

#[cfg(test)]
mod tests;
