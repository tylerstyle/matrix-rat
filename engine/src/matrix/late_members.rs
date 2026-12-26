//! Who came to a room or went from it after its list of members was fetched.
//!
//! The key of a message goes to the members in the SDK's store. The SDK fetches a room's
//! list once and takes it for whole from then on, and with sliding sync it leaves the state
//! events in a timeline alone: the members who changed are to come among the room's state.
//! Tuwunel (2.1) sends them there too, Continuwuity (26.11) in the timeline only. With that
//! alone, whoever joined later can read nothing of ours, and whoever left is still given the
//! keys.
//!
//! So the member events of every sync answer are held against the store here, and where the
//! two differ the list counts as missing again: the SDK fetches it before the next message is
//! encrypted, and nobody asks before that. Where the server sends the members itself the two
//! agree, and nothing is asked. A fetch also has the SDK start a new room key, so a new name
//! or picture is no reason for one.
//!
//! Four things it takes besides:
//! - A list that was asked for before somebody came can arrive after they did, counts as
//!   whole then, and a message may wait for just that list. So whoever came or went is saved
//!   as told at once ([`LateMembers::save`]): a list that lacks somebody takes nobody away.
//! - Such a list still has whoever went meanwhile. [`LateMembers::look_again`] looks once more
//!   when a list came.
//! - That a list is missing is saved, or a restart before the next message would lose it.
//! - What was never heard (an answer missed here, a list that was wrong before) shows in the
//!   server's counts: [`LateMembers::compare`] holds them against the store before a room is
//!   first written in.
//!
//! All of it is bounded, for a server that never agrees with itself: see [`TRIES`] and
//! [`LateMembers::compare`].

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::{AnySyncStateEvent, StateEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, UserId};
use matrix_sdk::sync::{JoinedRoomUpdate, RoomUpdates, State as SyncState};
use matrix_sdk::{Client, Room, RoomMemberships, StateChanges};
use matrix_sdk_base::RoomInfoNotableUpdateReasons;
use matrix_sdk_ui::RoomListService;
use matrix_sdk_ui::room_list_service::State as ListState;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::time::Instant;
use crate::{logsafe, rt};

/// The rooms at a time whose next list is looked at once more, as many as
/// `notify::OwnMembers` fetches lists of by itself. In a room beyond them a list still counts
/// as missing when somebody came or went.
const ROOMS: usize = 500;

/// The people of one room who are looked for in its next list, the latest of them.
const PEOPLE: usize = 200;

/// How often a list that came still without them is given up again. The first may have been
/// on its way when they came; the next was asked for after it.
const TRIES: u8 = 2;

/// The rooms whose counts are remembered (see [`LateMembers::compare`]).
const COMPARED: usize = 5000;

/// What the server told of the members, shared by the task that follows the sync and by
/// everything that writes in a room.
#[derive(Clone, Default)]
pub(super) struct LateMembers {
    known: Arc<Mutex<Known>>,
    /// The worker's write fence: nothing is saved while it is up.
    fenced: Arc<AtomicBool>,
    /// The room list of the session, and until when something sent past the send queues
    /// waits for it (see [`Self::before_sending`]).
    list: Option<(Arc<RoomListService>, Instant)>,
}

#[derive(Default)]
struct Known {
    /// Rooms whose next list is looked at once more, each by a task of its own.
    awaited: HashMap<OwnedRoomId, Awaited>,
    /// The rooms written in, or about to be, with the server's counts (joined, invited) that
    /// the list of each was last held against.
    compared: HashMap<OwnedRoomId, Option<(u64, u64)>>,
}

/// What a timeline tells of a person: how they stand to the room, and the event that says so.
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
fn may_be_encrypted(room: &Room) -> bool {
    let encryption = room.encryption_state();
    encryption.is_encrypted() || encryption.is_unknown()
}

/// Whose membership `event` tells of, if it is a member event.
fn member<T>(event: &Raw<T>) -> Option<(OwnedUserId, MembershipState)> {
    if event.get_field::<String>("type").ok()??.as_str() != "m.room.member" {
        return None;
    }
    let person = UserId::parse(event.get_field::<String>("state_key").ok()??).ok()?;
    let content = event.get_field::<serde_json::Value>("content").ok()??;
    let membership = content.get("membership")?.as_str()?;
    Some((person, MembershipState::from(membership)))
}

/// How those stand to the room whom only the timeline tells of: the last word on each, of the
/// latest [`PEOPLE`]. Whoever is among the room's state is in the store as the server has
/// them, and a timeline may tell of a time before that.
fn told_in_timeline(state: &SyncState, timeline: &[TimelineEvent]) -> HashMap<OwnedUserId, Told> {
    let mut people = HashMap::new();
    for event in timeline.iter().rev() {
        if people.len() >= PEOPLE {
            break;
        }
        if let Some((person, membership)) = member(event.raw()) {
            people
                .entry(person)
                .or_insert_with(|| (membership, event.raw().clone().cast_unchecked()));
        }
    }
    if !people.is_empty()
        && let SyncState::After(events) = state
    {
        for (person, _) in events.iter().filter_map(member) {
            people.remove(&person);
        }
    }
    people
}

/// Whether the store has `person` as the server told of them. One that cannot be read says
/// so too: asking the server again would not mend it.
async fn is_stored(room: &Room, person: &UserId, told: &MembershipState) -> bool {
    match room.get_member_no_sync(person).await {
        Ok(stored) => {
            let stored = stored.map(|member| member.membership().clone());
            if is_in(told) {
                stored.as_ref() == Some(told)
            } else {
                !stored.as_ref().is_some_and(is_in)
            }
        }
        Err(_) => true,
    }
}

/// How many people the store has in `room` who stand so to it.
async fn stored(room: &Room, memberships: RoomMemberships) -> Option<u64> {
    let client = room.client();
    let people = client
        .state_store()
        .get_user_ids(room.room_id(), memberships);
    Some(people.await.ok()?.len() as u64)
}

/// Waits until the room list is up to date, for `patience` at most: the first answer after a
/// start of the sync brings the rooms at its top, and the next (which waits for no news) a
/// hundred of them. A stopped or failed sync takes the list out of that state.
pub(super) async fn list_is_up_to_date(list: &RoomListService, patience: Duration) {
    let mut state = list.state();
    let runs = async {
        while !matches!(state.get(), ListState::Running) {
            if state.next().await.is_none() {
                return;
            }
        }
    };
    let _ = rt::timeout(patience, runs).await;
}

impl LateMembers {
    /// For a session with this room `list`, begun now. What is sent past the send queues
    /// waits for the list for `patience` from now on.
    pub(super) fn new(
        fenced: Arc<AtomicBool>,
        list: Arc<RoomListService>,
        patience: Duration,
    ) -> Self {
        Self {
            known: Arc::default(),
            fenced,
            list: Some((list, Instant::now() + patience)),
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
        loop {
            tokio::select! {
                news = updates.recv() => match news {
                    Ok(rooms) => {
                        for (room_id, update) in &rooms.joined {
                            if let Some(room) = client.get_room(room_id)
                                && self.heard(&room, update).await
                            {
                                looking.spawn(self.clone().look_again(room));
                            }
                        }
                    }
                    // Who came in the answers missed shows in the counts.
                    Err(RecvError::Lagged(_)) => {
                        let mut known = self.known();
                        known.compared.values_mut().for_each(|counts| *counts = None);
                    }
                    Err(RecvError::Closed) => return,
                },
                _ = looking.join_next(), if !looking.is_empty() => {}
            }
        }
    }

    /// Works in what a sync answer has of `room`. Whether its next list is now to be looked at
    /// ([`Self::look_again`]) and no task does yet.
    async fn heard(&self, room: &Room, update: &JoinedRoomUpdate) -> bool {
        if !may_be_encrypted(room) {
            return false;
        }
        let told = told_in_timeline(&update.state, &update.timeline.events);
        let mut start = false;
        if !told.is_empty() {
            let mut people = HashMap::new();
            let mut changed = Vec::new();
            for (person, (membership, event)) in told {
                if !is_stored(room, &person, &membership).await {
                    changed.push((person.clone(), event));
                }
                people.insert(person, membership);
            }
            let late = !changed.is_empty();
            self.save(room, changed).await;
            // While the list is missing it may be on its way, asked for before they went.
            if late || !room.are_members_synced() {
                start = self.wait_for(room, people);
            }
            if late {
                self.give_up_list(room).await;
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
    async fn save(&self, room: &Room, changed: Vec<(OwnedUserId, Raw<AnySyncStateEvent>)>) {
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
                    .map(|(person, event)| (person.to_string(), event)),
            );
        if let Err(err) = room.client().state_store().save_changes(&changes).await {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "could not save who came to a room or went"
            );
        }
    }

    fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::SeqCst) || super::is_browser_write_fenced_any()
    }

    /// Has the next list of `room` looked at for `people`. Whether that takes a new task.
    fn wait_for(&self, room: &Room, people: HashMap<OwnedUserId, MembershipState>) -> bool {
        let mut known = self.known();
        let rooms = known.awaited.len();
        match known.awaited.entry(room.room_id().to_owned()) {
            Entry::Occupied(mut awaited) => {
                let awaited = awaited.get_mut();
                awaited.tries = TRIES;
                for (person, told) in people {
                    if awaited.people.len() < PEOPLE || awaited.people.contains_key(&person) {
                        awaited.people.insert(person, told);
                    }
                }
                false
            }
            Entry::Vacant(room) if rooms < ROOMS => {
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
            let mut there = Vec::new();
            for (person, told) in people {
                if is_stored(&room, &person, &told).await {
                    there.push((person, told));
                }
            }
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
    pub(super) async fn compare(&self, room: &Room) {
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

    /// Before something is encrypted in `room` that does not go through its send queue (what an
    /// agent sends, a forwarded message): shortly after the start it waits for the room list, as the queues do.
    pub(super) async fn before_sending(&self, room: &Room) {
        if let Some((list, until)) = &self.list {
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                list_is_up_to_date(list, left).await;
            }
        }
        self.compare(room).await;
    }

    /// [`Self::compare`], for every room in which something waits to be sent.
    pub(super) async fn compare_where_something_waits(&self, client: &Client) {
        let rooms = client.state_store().load_rooms_with_unsent_requests().await;
        for room_id in rooms.unwrap_or_default() {
            if let Some(room) = client.get_room(&room_id) {
                self.compare(&room).await;
            }
        }
    }

    /// The list of `room` counts as missing from now on, also after a restart.
    async fn give_up_list(&self, room: &Room) {
        if !room.are_members_synced() {
            return;
        }
        // At once: a message may go out before the store is free.
        room.mark_members_missing();
        if self.is_fenced() {
            return;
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
        }
    }
}

#[cfg(test)]
mod tests;
