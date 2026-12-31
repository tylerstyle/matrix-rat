//! Who came to a room or went from it after its list of members was fetched.
//!
//! The key of a message goes to the members in the SDK's store. The SDK fetches a room's
//! list once and takes it for whole from then on, and with sliding sync it leaves the state
//! events in a timeline alone: the members who changed are to come among the room's state.
//! Tuwunel (2.1) sends them there too, Continuwuity (26.11) in the timeline only. With that
//! alone the list stays as it was when it was fetched.
//!
//! So the member events of every sync answer are held against the store here, and where the
//! two differ the list counts as missing again: it is fetched before the next message is
//! encrypted (by `Door::see_to_the_members`, or else by the SDK), and nobody asks before that.
//! Where the server sends the members itself the two agree, and nothing is asked. A fetch also has
//! the SDK start a new room key, so a new name or picture is no reason for one.
//!
//! What it takes besides:
//! - A list that was asked for before somebody came can arrive after they did, counts as
//!   whole then, and a message may wait for just that list. So whoever came or went is saved
//!   as told at once ([`LateMembers::save`]): a list that lacks somebody takes nobody away.
//! - Such a list still has whoever went meanwhile, and the SDK follows the devices of nobody it
//!   lacks. [`LateMembers::look_again`] looks once more when a list came.
//! - That a list is missing is saved, or a restart before the next message would lose it.
//! - What was never heard (an answer missed here, a list that was wrong before) shows in the
//!   server's counts: [`LateMembers::compare`] holds them against the store when a room is opened,
//!   when an answer brings something of it, and when somebody may have been missed.
//! - In a room that is known not to be encrypted nobody is given a key, and nothing of this is done.
//!   So the list of an encrypted room is given up once since it is encrypted: see [`since_encrypted`],
//!   and [`on_its_way`] for one that was asked for before that and comes after it.
//! - While the sync is down, nobody hears who comes. What goes out then all the same has the list
//!   asked for first, once for each time the sync is down.
//!
//! When somebody may have been missed is not known here. Whoever sends says so ([`LateMembers::see_to`]):
//! the owner of the send queues (`outbox`) before it lets a room go on, and the door (`direct`) before
//! something goes out past them. While all is well nobody holds the counts against the list for a
//! message. Only whether the list was given up since the room is encrypted is asked before each.
//!
//! In rooms that are not encrypted the list stays as it was when it was fetched, on a server that
//! tells of the members in the timeline only.
//!
//! All of it is bounded, for a server that never agrees with itself: see [`TRIES`] and
//! [`LateMembers::compare`].
//!
//! What stays: beyond the hundred rooms at the top of the list, the counts may be old when what
//! waited goes out; one who came and one who went while nothing was heard do not show in them;
//! and until it is noticed that a sync hangs, its last answer counts as current. (That the computer
//! slept is noticed at once.)

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
#[cfg(test)]
use std::time::Duration;

use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedState, TimelineEvent};
use matrix_sdk::ruma::events::room::member::{MembershipState, SyncRoomMemberEvent};
use matrix_sdk::ruma::events::{AnySyncStateEvent, StateEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, RoomId};
use matrix_sdk::sync::{JoinedRoomUpdate, RoomUpdates, State as SyncState};
use matrix_sdk::{Client, Room, RoomMemberships, RoomState, StateChanges};
use matrix_sdk_base::RoomInfoNotableUpdateReasons;
use matrix_sdk_ui::RoomListService;
use matrix_sdk_ui::room_list_service::State as ListState;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use super::outbox::{Input, Outbox};
use crate::{logsafe, rt};

mod on_its_way;
mod since_encrypted;

/// The rooms at a time whose next list is looked at once more, as many as
/// `notify::OwnMembers` fetches lists of by itself. In a room beyond them a list still counts
/// as missing when somebody came or went.
const ROOMS: usize = 500;

/// The people of one room who are worked in from one answer, and looked for in the next list:
/// the latest of them.
const PEOPLE: usize = 200;

/// How often a list that came still without them is given up again. The first may have been
/// on its way when they came; the next was asked for after it.
const TRIES: u8 = 2;

/// The rooms of which it is remembered what was looked at (see [`LateMembers::compare`] and
/// [`LateMembers::see_to`]).
const COMPARED: usize = 5000;

/// What the server told of the members, shared by the task that follows the sync and by
/// everything that writes in a room.
#[derive(Clone, Default)]
pub(super) struct LateMembers {
    known: Arc<Mutex<Known>>,
    /// The worker's write fence: nothing is saved while it is up.
    fenced: Arc<AtomicBool>,
    /// The room list of the session.
    list: Option<Arc<RoomListService>>,
    /// Somebody was saved ([`Self::saved`]).
    news: Arc<tokio::sync::Notify>,
    /// Whoever turns the send queues, in a session.
    outbox: Option<Outbox>,
    /// The rooms whose list was given up since they are encrypted.
    since_encrypted: Arc<tokio::sync::Mutex<since_encrypted::SinceEncrypted>>,
    /// How long the next that looks at a room is held up ([`Self::hold_next`]).
    #[cfg(test)]
    holds: Arc<Mutex<Option<Duration>>>,
}

#[derive(Default)]
struct Known {
    /// Rooms whose next list is looked at once more, each by a task of its own.
    awaited: HashMap<OwnedRoomId, Awaited>,
    /// The rooms written in, or about to be, with the server's counts (joined, invited) that
    /// the list of each was last held against.
    compared: HashMap<OwnedRoomId, Option<(u64, u64)>>,
    /// The rooms whose list was given up because nobody told who came, each with the highest number
    /// by which that was asked for ([`LateMembers::see_to`]).
    seen_to: HashMap<OwnedRoomId, u64>,
    /// Until somebody asks ([`LateMembers::saved`]).
    saved: Saved,
    /// The rooms that the user is not in ([`LateMembers::tell_where_the_user_is_again`]). No more than
    /// the SDK knows.
    away: HashSet<OwnedRoomId>,
    /// The rooms whose list is on its way.
    on_its_way: HashMap<OwnedRoomId, on_its_way::OnItsWay>,
}

/// The rooms of which somebody was saved: `rooms`, at most [`ROOMS`] of them, and where that
/// was too few also `others`, of which no more is known.
#[derive(Default)]
pub(super) struct Saved {
    pub rooms: HashSet<OwnedRoomId>,
    pub others: bool,
}

impl Saved {
    fn add(&mut self, room: &RoomId) {
        if self.rooms.len() < ROOMS {
            self.rooms.insert(room.to_owned());
        } else {
            self.others |= !self.rooms.contains(room);
        }
    }
}

/// What an answer tells of a person: how they stand to the room, and the event that says so.
type Told = (MembershipState, Raw<AnySyncStateEvent>);

struct Awaited {
    /// How each person stands to the room, as the server told last.
    people: HashMap<OwnedUserId, MembershipState>,
    tries: u8,
}

/// Whether somebody who stands so to a room is given the keys of its messages.
fn is_in(membership: &MembershipState) -> bool {
    matches!(membership, MembershipState::Join | MembershipState::Invite)
}

/// Whether the messages in `room` are encrypted, or may be: that is not known in its first
/// moments, and these are the ones in which people come.
pub(super) fn may_be_encrypted(room: &Room) -> bool {
    let encryption = room.encryption_state();
    encryption.is_encrypted() || encryption.is_unknown()
}

/// Whose membership `event` tells of, if it is a member event that can be read: the store files
/// one that cannot, and leaves the person as they were.
fn member<T>(event: &Raw<T>) -> Option<(OwnedUserId, Told)> {
    if event.get_field::<String>("type").ok()??.as_str() != "m.room.member" {
        return None;
    }
    let read = event
        .deserialize_as_unchecked::<SyncRoomMemberEvent>()
        .ok()?;
    let told = (read.membership().clone(), event.clone().cast_unchecked());
    Some((read.state_key().clone(), told))
}

/// The last word of `timeline` on each of its latest [`PEOPLE`].
fn told_in_timeline(timeline: &[TimelineEvent]) -> HashMap<OwnedUserId, Told> {
    let mut people = HashMap::new();
    for event in timeline.iter().rev() {
        if people.len() >= PEOPLE {
            break;
        }
        if let Some((person, told)) = member(event.raw()) {
            people.entry(person).or_insert(told);
        }
    }
    people
}

/// Whether somebody of whom the store says `stored` is there as `told`.
fn is_as_told(stored: Option<&MembershipState>, told: &MembershipState) -> bool {
    if is_in(told) {
        stored == Some(told)
    } else {
        !stored.is_some_and(is_in)
    }
}

/// How `people` stand to `room` in the store; not one who is not there. `None` if it cannot be
/// read: asking the server again would not mend that.
async fn stored_of(
    room: &Room,
    people: impl Iterator<Item = &OwnedUserId>,
) -> Option<HashMap<OwnedUserId, MembershipState>> {
    let people: Vec<&str> = people.map(|person| person.as_str()).collect();
    let client = room.client();
    let events = client.state_store().get_state_events_for_keys(
        room.room_id(),
        StateEventType::RoomMember,
        &people,
    );
    let stored = events.await.ok()?.into_iter().filter_map(|event| {
        let (person, (membership, _)) = match event {
            RawAnySyncOrStrippedState::Sync(event) => member(&event),
            RawAnySyncOrStrippedState::Stripped(event) => member(&event),
        }?;
        Some((person, membership))
    });
    Some(stored.collect())
}

/// The list of `room` counts as missing from now on. Whether it counted as whole.
fn give_up(room: &Room) -> bool {
    let whole = room.are_members_synced();
    if whole {
        room.mark_members_missing();
    }
    whole
}

/// How many people the store has in `room` who stand so to it.
async fn stored(room: &Room, memberships: RoomMemberships) -> Option<u64> {
    let client = room.client();
    let people = client
        .state_store()
        .get_user_ids(room.room_id(), memberships);
    Some(people.await.ok()?.len() as u64)
}

/// The rooms of `client` that the user is not in.
fn not_joined(client: &Client) -> HashSet<OwnedRoomId> {
    let rooms = client.rooms().into_iter();
    let away = rooms.filter(|room| room.state() != RoomState::Joined);
    away.map(|room| room.room_id().to_owned()).collect()
}

impl LateMembers {
    /// For a session with this room `list`.
    pub(super) fn new(fenced: Arc<AtomicBool>, list: Arc<RoomListService>) -> Self {
        Self {
            known: Arc::default(),
            fenced,
            list: Some(list),
            news: Arc::default(),
            outbox: None,
            since_encrypted: Arc::default(),
            #[cfg(test)]
            holds: Arc::default(),
        }
    }

    /// Has this `outbox` hear when news of the members were missed, and which rooms the user leaves or
    /// is in again. Before the sync begins: its first answer may tell of one.
    pub(super) fn telling(mut self, outbox: Outbox, client: &Client) -> Self {
        self.known().away = not_joined(client);
        self.outbox = Some(outbox);
        self
    }

    fn tell(&self, input: Input) {
        if let Some(outbox) = &self.outbox {
            outbox.tell(input);
        }
    }

    /// Nobody listened for a while, so who came or went meanwhile was not heard of, nor whether the
    /// user did.
    pub(super) fn missed_some(&self, client: &Client) {
        self.tell(Input::MembersUnsure);
        self.known().away = not_joined(client);
        // (After that: now what waits is looked up in all rooms that the user is in by then.)
        self.tell(Input::NewsLost);
    }

    /// What lies in the send queue of a room that the user is not in is left out of every look, and
    /// nobody would look there again once they are back. To be asked whenever that may be so.
    pub(super) fn tell_where_the_user_is_again(&self, client: &Client) {
        let is_back = |room: &OwnedRoomId| {
            let room = client.get_room(room);
            room.is_some_and(|room| room.state() == RoomState::Joined)
        };
        let back: Vec<_> = self.known().away.extract_if(is_back).collect();
        for room in back {
            self.tell(Input::Changed(room));
        }
    }

    /// For a worker with this write fence, and no room list.
    #[cfg(test)]
    pub(super) fn fenced_by(fenced: Arc<AtomicBool>) -> Self {
        Self {
            fenced,
            ..Self::default()
        }
    }

    /// Holds the next that looks at a room up for `long`, before the room's list is given up
    /// ([`Self::see_to`]).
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

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Follows the sync answers, for the session. An answer is read as a whole, not event by
    /// event through a handler: the last word on a person counts, and what the room's state
    /// says goes before what its timeline does.
    pub(super) async fn follow(
        self,
        client: Client,
        mut updates: broadcast::Receiver<RoomUpdates>,
    ) {
        // The tasks of an earlier run ended with it.
        self.known().awaited.clear();
        let mut looking = rt::JoinSet::new();
        // (Where an earlier run ended by a crash, answers were missed since.)
        self.see_to_all_encrypted(&client).await;
        loop {
            tokio::select! {
                news = updates.recv() => match news {
                    Ok(rooms) => {
                        // At once: a message may go out before the rest is worked in.
                        self.see_who_is_encrypted(&client, &rooms).await;
                        for (room_id, update) in &rooms.joined {
                            if let Some(room) = client.get_room(room_id)
                                && self.heard(&room, update).await
                            {
                                looking.spawn(self.clone().look_again(room));
                            }
                        }
                        // (Somebody who was put out may be invited again by now.)
                        let away = rooms.left.keys().chain(rooms.invited.keys());
                        for room_id in away.chain(rooms.knocked.keys()) {
                            self.known().away.insert(room_id.clone());
                            self.tell(Input::Left(room_id.clone()));
                        }
                        self.tell_where_the_user_is_again(&client);
                    }
                    // Who came in the answers missed shows in the counts.
                    Err(RecvError::Lagged(_)) => {
                        let forgets = |counts: &mut Option<_>| *counts = None;
                        self.known().compared.values_mut().for_each(forgets);
                        self.missed_some(&client);
                        self.see_to_all_encrypted(&client).await;
                    }
                    Err(RecvError::Closed) => return,
                },
                _ = looking.join_next(), if !looking.is_empty() => {}
            }
        }
    }

    /// What `update` tells of the members of `room`, and whether its timeline tells of any. What
    /// the room's state says goes before what the timeline does, which may be of a time before
    /// it. The store has the state already, so of those who are in the state alone there is
    /// something to do only if an older timeline was worked in after it, which the next look at
    /// the state puts right.
    fn told(&self, room: &Room, update: &JoinedRoomUpdate) -> (HashMap<OwnedUserId, Told>, bool) {
        let mut people = told_in_timeline(&update.timeline.events);
        let in_timeline = !people.is_empty();
        if let SyncState::After(state) = &update.state {
            let known = self.known();
            let awaited = known.awaited.get(room.room_id());
            for (person, told) in state.iter().filter_map(member) {
                if people.len() < PEOPLE
                    || people.contains_key(&person)
                    || awaited.is_some_and(|awaited| awaited.people.contains_key(&person))
                {
                    people.insert(person, told);
                }
            }
        }
        (people, in_timeline)
    }

    /// Works in what a sync answer has of `room`. Whether its next list is now to be looked at
    /// ([`Self::look_again`]) and no task does yet.
    async fn heard(&self, room: &Room, update: &JoinedRoomUpdate) -> bool {
        if !may_be_encrypted(room) {
            self.nobody_looks(room.room_id());
            return false;
        }
        let (told, in_timeline) = self.told(room, update);
        let mut start = false;
        if !told.is_empty()
            && let Some(stored) = stored_of(room, told.keys()).await
        {
            // A list on its way was asked for before they came or went.
            let on_its_way = in_timeline && !room.are_members_synced();
            let people = told
                .iter()
                .map(|(person, (membership, _))| (person.clone(), membership.clone()))
                .collect();
            let changed: Vec<_> = told
                .into_iter()
                .filter(|(person, (told, _))| !is_as_told(stored.get(person), told))
                .collect();
            let late = !changed.is_empty();
            // At once: a message may go out before the store is free.
            let given_up = late && give_up(room);
            start = self.wait_for(room, people, late, on_its_way);
            self.save(room, changed).await;
            if given_up {
                self.save_given_up(room).await;
            }
        }
        // (Only where this was asked for before: a room nobody writes in can wait.)
        if self.known().compared.contains_key(room.room_id()) {
            self.compare(room).await;
        }
        start
    }

    /// Has those who `changed` stand to `room` as told in the store from now on, by the events
    /// that tell of them.
    async fn save(&self, room: &Room, changed: Vec<(OwnedUserId, Told)>) {
        if changed.is_empty() || self.is_fenced() {
            return;
        }
        let mut changes = StateChanges::default();
        changes
            .state
            .entry(room.room_id().to_owned())
            .or_default()
            .entry(StateEventType::RoomMember)
            .or_default()
            .extend(
                changed
                    .into_iter()
                    .map(|(person, (_, event))| (person.to_string(), event)),
            );
        if let Err(err) = room.client().state_store().save_changes(&changes).await {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "could not save who came to a room or went"
            );
            return;
        }
        self.known().saved.add(room.room_id());
        self.news.notify_one();
    }

    /// The rooms of which somebody was saved since this was asked last, as soon as there is
    /// one: the SDK called them after their members before that (see `names`).
    pub(super) async fn saved(&self) -> Saved {
        loop {
            let saved = std::mem::take(&mut self.known().saved);
            if !saved.rooms.is_empty() {
                return saved;
            }
            self.news.notified().await;
        }
    }

    pub(super) fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::SeqCst) || super::is_browser_write_fenced_any()
    }

    /// Has the next list of `room` looked at for `people`, if it is already, or if somebody
    /// is `late` or a list `on_its_way` that may lack them. Whether that takes a new task.
    fn wait_for(
        &self,
        room: &Room,
        people: HashMap<OwnedUserId, MembershipState>,
        late: bool,
        on_its_way: bool,
    ) -> bool {
        let mut known = self.known();
        let rooms = known.awaited.len();
        match known.awaited.entry(room.room_id().to_owned()) {
            Entry::Occupied(mut awaited) => {
                let awaited = awaited.get_mut();
                if late {
                    awaited.tries = TRIES;
                }
                for (person, told) in people {
                    if awaited.people.len() < PEOPLE || awaited.people.contains_key(&person) {
                        awaited.people.insert(person, told);
                    }
                }
                false
            }
            Entry::Vacant(room) if (late || on_its_way) && rooms < ROOMS => {
                room.insert(Awaited {
                    people,
                    tries: TRIES,
                });
                true
            }
            Entry::Vacant(_) => false,
        }
    }

    /// Whenever a list of `room` came: whether it has everybody as the server told of them. If
    /// not it counts as missing again, a few times ([`TRIES`]).
    ///
    /// Whoever is in is to be among the people whose devices the SDK follows, too: a list that
    /// lacks them leaves them out there, and then each message asks for their devices anew.
    async fn look_again(self, room: Room) {
        let mut changes = room.subscribe_info();
        loop {
            while !room.are_members_synced() {
                if changes.next().await.is_none() {
                    self.known().awaited.remove(room.room_id());
                    return;
                }
            }
            let Some(people) = self
                .known()
                .awaited
                .get(room.room_id())
                .map(|awaited| awaited.people.clone())
            else {
                return;
            };
            let stored = stored_of(&room, people.keys()).await;
            let followed = if room.encryption_state().is_encrypted() {
                room.client().encryption().tracked_users().await.ok()
            } else {
                None
            };
            let is_there = |person: &OwnedUserId, told: &MembershipState| {
                let stored = stored.as_ref();
                let followed = followed.as_ref();
                stored.is_none_or(|stored| is_as_told(stored.get(person), told))
                    && (!is_in(told) || followed.is_none_or(|followed| followed.contains(person)))
            };
            let there = people
                .into_iter()
                .filter(|(person, told)| is_there(person, told))
                .collect();
            if !self.still_missing(&room, there) {
                return;
            }
            self.give_up_list(&room).await;
        }
    }

    /// Takes off who is `there` now, as the server told. Whether anybody else is waited for
    /// still, and may be once more.
    fn still_missing(&self, room: &Room, there: Vec<(OwnedUserId, MembershipState)>) -> bool {
        let mut known = self.known();
        let Some(awaited) = known.awaited.get_mut(room.room_id()) else {
            return false;
        };
        for (person, told) in there {
            // (The server may have told something newer of them meanwhile.)
            if awaited.people.get(&person) == Some(&told) {
                awaited.people.remove(&person);
            }
        }
        if awaited.people.is_empty() || awaited.tries == 0 {
            known.awaited.remove(room.room_id());
            return false;
        }
        awaited.tries -= 1;
        true
    }

    /// Holds the counts the server gives for `room` against its list, if that counts as whole:
    /// who came or went unheard shows there. Each pair of counts is looked at once, so a server
    /// that counts otherwise than it lists costs one fetch for them, not one for each message.
    ///
    /// Not while the room list is out of date: a list fetched since is newer than the counts.
    pub(super) async fn compare(&self, room: &Room) {
        self.see_to_if_encrypted(room).await;
        let counts = (room.joined_members_count(), room.invited_members_count());
        let known = {
            let mut known = self.known();
            if known.compared.len() >= COMPARED {
                known.compared.clear();
            }
            *known.compared.entry(room.room_id().to_owned()).or_default()
        };
        // (We are in the room: a server that says nobody is has told no count.)
        if counts.0 == 0
            || !room.are_members_synced()
            || !may_be_encrypted(room)
            || known == Some(counts)
            || !self.has_list()
        {
            return;
        }
        let (Some(joined), Some(invited)) = (
            stored(room, RoomMemberships::JOIN).await,
            stored(room, RoomMemberships::INVITE).await,
        ) else {
            return;
        };
        self.known()
            .compared
            .insert(room.room_id().to_owned(), Some(counts));
        if (joined, invited) != counts {
            self.give_up_list(room).await;
        }
    }

    /// Sees to it that what is encrypted next for `room` is for everybody who is in there.
    ///
    /// While nobody tells who comes (`blind`: the sync is down, or came to no answer in time) the
    /// counts that are known here prove nothing. The room's list counts as missing then, and is asked
    /// for, which may work all the same. That once for each `number`, which rises whenever somebody
    /// may have been missed since: each fetch has the SDK start a new room key, for everybody in the
    /// room.
    pub(super) async fn see_to(&self, room: &Room, number: u64, blind: bool) {
        if !blind {
            self.compare(room).await;
            return;
        }
        self.see_to_if_encrypted(room).await;
        if !may_be_encrypted(room) {
            return;
        }
        // Noted before anything is waited for: whoever asks by the same number meanwhile must not give
        // the list up, too, which may have been fetched by then.
        let first = {
            let mut known = self.known();
            if known.seen_to.len() >= COMPARED {
                known.seen_to.clear();
            }
            let seen = known.seen_to.entry(room.room_id().to_owned()).or_default();
            let first = *seen < number;
            *seen = number.max(*seen);
            first
        };
        if first {
            #[cfg(test)]
            self.may_be_held().await;
            self.give_up_list(room).await;
        }
    }

    /// Whether the room list is up to date.
    fn has_list(&self) -> bool {
        let list = self.list.as_ref();
        list.is_none_or(|list| matches!(list.state().get(), ListState::Running))
    }

    /// The list of `room` counts as missing from now on, also after a restart.
    pub(super) async fn give_up_list(&self, room: &Room) {
        if give_up(room) {
            self.save_given_up(room).await;
        }
    }

    /// Saves that the list of `room` was given up ([`give_up`]). Whether that could be done.
    async fn save_given_up(&self, room: &Room) -> bool {
        if self.is_fenced() {
            return false;
        }
        let saved = room
            .update_and_save_room_info(|mut info| {
                info.mark_members_missing();
                (info, RoomInfoNotableUpdateReasons::empty())
            })
            .await;
        if let Err(err) = saved {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "could not save that a room's members are to be fetched"
            );
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests;
