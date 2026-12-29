//! What the owner has looked up ([`Question`]), and that there is always an answer.
//!
//! Reading the store and asking the server take a while, so it is done in tasks beside the owner. The
//! rules wait for what comes of it: without an answer about the queues they would never ask for them
//! again, and a room without one about its people waits for as long as it may. So whatever goes wrong
//! here, a store that cannot be read or a panic, ends in an answer that says so. Only a look that a
//! pause or the end has cut short has none.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::{Client, Room, RoomState, SendOutsideWasm, SyncOutsideWasm};
use matrix_sdk_base::store::{
    DependentQueuedRequest, DependentQueuedRequestKind, DynStateStore, StoreError,
};

use super::{Devices, Input, Question, Queue};
use crate::crash::catch_unwind_future;
use crate::matrix::direct::{Blocked, Door};
use crate::matrix::late_devices::LateDevices;

/// How long a list of members is waited for. The room does so for a few seconds only (`rules`), and what
/// goes out in it then waits for the same answer. So this is as long as the SDK would wait for it.
const LIST: Duration = Duration::from_secs(60);

/// Who finds out about the people in rooms.
pub(in crate::matrix) trait AsksForPeople:
    Clone + SendOutsideWasm + SyncOutsideWasm + 'static
{
    /// What lies in the queues of `rooms`, and with `everywhere` of any other room where a message
    /// waits. `None` if the store could not be read. (Here, so that a test can count the looks and
    /// hold one up.)
    fn queues(
        self,
        client: Client,
        rooms: Vec<OwnedRoomId>,
        everywhere: bool,
    ) -> impl Future<Output = Option<BTreeMap<OwnedRoomId, Queue>>> + SendOutsideWasm {
        what_waits(client, rooms, everywhere)
    }

    /// Asks the server for the devices of the people in `rooms`. Says of which rooms it got to know
    /// what.
    fn devices(
        self,
        rooms: Vec<OwnedRoomId>,
    ) -> impl Future<Output = Vec<(Vec<OwnedRoomId>, Devices)>> + SendOutsideWasm;

    /// Sees to it that the next message in each of `rooms` is for everybody who is in there. `number`
    /// is that of the question, and `blind` whether what is known here of the members proves nothing.
    /// Says why if it was cut short.
    fn members(
        self,
        rooms: Vec<OwnedRoomId>,
        number: u64,
        blind: bool,
    ) -> impl Future<Output = Result<(), Blocked>> + SendOutsideWasm;
}

/// In a session: the server is asked for the devices, and the members are looked at as the session
/// remembers them.
#[derive(Clone)]
pub(in crate::matrix) struct People {
    pub(in crate::matrix) client: Client,
    pub(in crate::matrix) devices: LateDevices,
    /// It remembers the members, and loads the lists.
    pub(in crate::matrix) door: Door,
}

impl People {
    fn rooms(&self, ids: &[OwnedRoomId]) -> Vec<Room> {
        let rooms = ids.iter().filter_map(|id| self.client.get_room(id));
        rooms.collect()
    }
}

impl AsksForPeople for People {
    async fn devices(self, rooms: Vec<OwnedRoomId>) -> Vec<(Vec<OwnedRoomId>, Devices)> {
        let rooms = self.rooms(&rooms);
        self.devices.ask_about(&rooms, None).await
    }

    async fn members(
        self,
        rooms: Vec<OwnedRoomId>,
        number: u64,
        blind: bool,
    ) -> Result<(), Blocked> {
        for room in self.rooms(&rooms) {
            let looks = self.door.see_to_the_members(&room, number, blind, LIST);
            looks.await?;
        }
        Ok(())
    }
}

/// The answers to `question`. (Which of the rooms that are on went off, the owner sees for itself when
/// it hears them.)
pub(super) async fn answer(
    question: Question,
    client: Client,
    people: impl AsksForPeople,
) -> Vec<Input> {
    match question {
        Question::Waiting {
            number,
            rooms,
            on,
            everywhere,
        } => {
            let looks = async { people.queues(client, rooms, everywhere).await };
            let found = catch_unwind_future(looks).await.ok().flatten();
            if found.is_none() {
                tracing::warn!("what waits to be sent could not be looked up");
            }
            vec![Input::Waiting {
                number,
                found,
                still: on,
            }]
        }
        Question::Devices { number, rooms } => {
            let asks = async { people.devices(rooms.clone()).await };
            let mut answers = catch_unwind_future(asks).await.unwrap_or_default();
            // Whoever is not named was not asked for.
            let named: BTreeSet<_> = answers.iter().flat_map(|(rooms, _)| rooms).collect();
            let others = rooms.iter().filter(|room| !named.contains(room));
            let others: Vec<_> = others.cloned().collect();
            answers.push((others, Devices::LeftOut));
            let answers = answers.into_iter().filter(|(rooms, _)| !rooms.is_empty());
            let input = |(rooms, answer)| Input::Devices {
                number,
                rooms,
                answer,
            };
            answers.map(input).collect()
        }
        Question::Members {
            number,
            rooms,
            blind,
        } => {
            let looks = async { people.members(rooms.clone(), number, blind).await };
            match catch_unwind_future(looks).await {
                // (The message goes all the same if that panics.)
                Ok(Ok(())) | Err(_) => vec![Input::Members { number, rooms }],
                // The fence may be down again before anybody else has seen it: only this says that the
                // look has to be had again. (While it is up nobody asks, so that cannot go round.)
                Ok(Err(Blocked::Fenced)) => vec![Input::MembersUnsure],
                // When that is over the number for the members rises anyway, and they are asked for by
                // the new one. If it rose for this, too, that could go round without an end.
                Ok(Err(
                    Blocked::Over
                    | Blocked::Broken
                    | Blocked::Paused
                    | Blocked::NotReady
                    | Blocked::NotJoined,
                )) => Vec::new(),
            }
        }
    }
}

/// See [`AsksForPeople::queues`].
pub(super) async fn what_waits(
    client: Client,
    rooms: Vec<OwnedRoomId>,
    everywhere: bool,
) -> Option<BTreeMap<OwnedRoomId, Queue>> {
    let store = client.state_store();
    let mut all = BTreeSet::from_iter(rooms);
    if everywhere {
        all.extend(store.load_rooms_with_unsent_requests().await.ok()?);
    }
    let mut found = BTreeMap::new();
    for room in all {
        let queue = queue_of(store, &room).await.ok()?;
        found.insert(room, queue);
    }
    // Last of all: that a room was left meanwhile is told of those only that the rules know.
    found.retain(|room, _| {
        let room = client.get_room(room);
        room.is_some_and(|room| room.state() == RoomState::Joined)
    });
    Some(found)
}

/// How often it is looked again where something is just being made ready.
const AGAIN: usize = 5;

/// What lies in the queue of `room`.
///
/// What is to be sent after something else (the file after its small version, an edit of a message
/// that was on its way) lies apart from the queue, as a *dependent* one, and comes into it once the
/// other is with the server. Nobody is told of that. So both are looked at, and it must not be missed
/// between the two.
async fn queue_of(store: &DynStateStore, room: &RoomId) -> Result<Queue, StoreError> {
    let mut dependents = store.load_dependent_queued_requests(room).await?;
    for _ in 0..AGAIN {
        let requests = store.load_send_queue_requests(room).await?;
        let first = requests.first();
        // These go before anything else that waits, also before what was refused. (If one was made
        // ready between the two readings, the SDK tells right after it that the other was sent, and
        // then it is looked again.)
        if dependents.iter().any(is_ready) || first.is_some_and(|first| !first.is_wedged()) {
            return Ok(Queue::Ready);
        }
        if first.is_some() {
            return Ok(Queue::Blocked);
        }
        if !dependents.iter().any(goes_through_the_queue) {
            return Ok(Queue::Empty);
        }
        // Something waits for another that is not there. Either that was sent this very moment, and
        // then the store says so by now, or it is gone for good.
        let before = std::mem::replace(
            &mut dependents,
            store.load_dependent_queued_requests(room).await?,
        );
        let number = |one: &DependentQueuedRequest| one.own_transaction_id.clone();
        if !dependents.iter().any(is_ready)
            && before.iter().map(number).eq(dependents.iter().map(number))
        {
            return Ok(Queue::Empty);
        }
    }
    Ok(Queue::Ready)
}

/// Whether what it was to be sent after is with the server.
fn is_ready(dependent: &DependentQueuedRequest) -> bool {
    dependent.parent_key.is_some() && goes_through_the_queue(dependent)
}

/// Not so a deletion: the SDK sends that itself, past the queue. One that failed stays where it is,
/// and would keep the room on for good.
fn goes_through_the_queue(dependent: &DependentQueuedRequest) -> bool {
    !matches!(
        dependent.kind,
        DependentQueuedRequestKind::RedactEventWithReason { .. }
    )
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
