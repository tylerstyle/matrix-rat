//! Changes of messages that the SDK may drop without a word.
//!
//! A message can be changed while it is on its way to the server. The SDK notes the change beside the
//! send queue then, and makes a message of its own out of it once the first one is there. For that it
//! needs that one as the server has it, and asks for it. If it does not get it the change is dropped,
//! with a line in the SDK's log and nothing else (matrix-sdk 0.21.0,
//! `try_apply_single_dependent_request`).
//!
//! So such a change is watched here until it is in the queue, or gone. The app keeps for as long what
//! the user has written ([`MatrixEvent::EditNoted`]), and gets the [`Answer`] in the end.
//!
//! The one who watches stops with the session, and the store and the app both still have the change. So
//! the app asks the next session what became of it (`MatrixCmd::WatchEdits`). If it is in the store no
//! more by then, nobody may know whether it was sent or dropped.

use std::collections::VecDeque;
use std::time::Duration;

use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedTransactionId, RoomId, TransactionId};
use matrix_sdk::{Client, Room, SendOutsideWasm};
use matrix_sdk_base::store::{DependentQueuedRequestKind, SentRequestKey, StoreError};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::to_send::{HEARD_LOOK, HEARD_LOOKS, Went};
use crate::matrix::MatrixEvent;
use crate::matrix::lanes::{Answer, Why};
use crate::model::ItemRef;
use crate::{logsafe, rt};

/// How long it is until the next look, at first and at most. A message may be on its way for minutes.
const SOON: Duration = Duration::from_millis(50);
const LATER: Duration = Duration::from_secs(2);

/// So many deleted messages are remembered. A change of one of them is a moment behind the deletion.
const DELETED: usize = 20;

/// What is said of a change that was dropped.
const DROPPED: &str = "the message you changed could not be loaded";

/// A change of a message that is noted beside the send queue, in words that hold from one session to the
/// next.
#[derive(Clone, PartialEq, Eq)]
pub struct NotedEdit {
    /// The app's number for the change.
    pub send: u64,
    pub room_id: String,
    /// The message and its change, by their numbers in the send queue.
    pub message: String,
    pub change: String,
}

/// (By hand: no ids.)
impl std::fmt::Debug for NotedEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotedEdit")
            .field("send", &self.send)
            .finish_non_exhaustive()
    }
}

/// A change of a message that is noted beside the send queue.
pub(super) struct Beside {
    room: OwnedRoomId,
    /// The message and its change, by their numbers in the queue.
    message: OwnedTransactionId,
    change: OwnedTransactionId,
}

impl Beside {
    /// For the app, which calls the change `send`.
    pub(super) fn named(&self, send: u64) -> NotedEdit {
        NotedEdit {
            send,
            room_id: self.room.to_string(),
            message: self.message.to_string(),
            change: self.change.to_string(),
        }
    }

    /// `None`: it names no room.
    pub(super) fn of(edit: NotedEdit) -> Option<Self> {
        Some(Self {
            room: edit.room_id.try_into().ok()?,
            message: edit.message.into(),
            change: edit.change.into(),
        })
    }
}

/// The change of `message` that was written into the send queue of `room` last, if it is noted beside
/// it. (Mostly it is not: the message still waits itself, and says the new text now.)
pub(super) async fn beside(room: &Room, message: &TransactionId) -> Option<Beside> {
    let client = room.client();
    let noted = client
        .state_store()
        .load_dependent_queued_requests(room.room_id());
    let noted = match noted.await {
        Ok(noted) => noted,
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not look for a change that is noted");
            return None;
        }
    };
    let is_of_it = |kind: &DependentQueuedRequestKind| {
        matches!(kind, DependentQueuedRequestKind::EditEvent { .. })
    };
    let mut changes = noted.into_iter().rev();
    let last = changes.find(|it| it.parent_transaction_id == *message && is_of_it(&it.kind))?;
    Some(Beside {
        room: room.room_id().to_owned(),
        message: message.to_owned(),
        change: last.own_transaction_id.into(),
    })
}

struct Watched {
    beside: Beside,
    /// The number of the change for the app, if it keeps what was written.
    send: Option<u64>,
    answer: Answer,
    /// [`Went::missed`] when it began.
    missed: usize,
    /// What the server calls the message, once that is known. ([`Went`] does not keep it for ever.)
    sent: Option<OwnedEventId>,
    /// The change was in the store at some time since this session began.
    was_here: bool,
    /// How often it was looked for since it is neither beside the queue nor in it.
    looks: usize,
    became: Option<Became>,
}

/// What became of a change.
enum Became {
    /// It is in the send queue, went out from there, or has nothing to change any more.
    Queued,
    Dropped,
    /// It is in the queue no more, and whether it went out was not heard.
    Unknown,
}

enum Told {
    Watch(Box<Watched>),
    /// The user changed the message again, or threw the change away as it was refused. Nobody waits for
    /// an earlier change.
    Over(ItemRef),
    /// The user deleted the message. Nobody waits for any change of it.
    Deleted(ItemRef),
}

/// Watches the changes that are noted beside the send queues.
#[derive(Clone)]
pub(super) struct Noted {
    tells: UnboundedSender<Told>,
    went: Went,
}

impl Noted {
    /// For the queues of `client`, until the task it does that in is stopped. Nothing is said then: the
    /// store has the changes, and they go out in the next session. `is_left`: whether the user is in a
    /// room no more.
    pub(super) fn watch(
        client: Client,
        went: Went,
        is_left: impl Fn(&RoomId) -> bool + SendOutsideWasm + 'static,
    ) -> (Self, rt::JoinHandle<()>) {
        let (noted, watches) = Self::to_watch(client, went, is_left);
        (noted, rt::spawn(watches))
    }

    /// The same, but nothing is looked at before the future is polled.
    pub(super) fn to_watch(
        client: Client,
        went: Went,
        is_left: impl Fn(&RoomId) -> bool + SendOutsideWasm + 'static,
    ) -> (Self, impl Future<Output = ()> + SendOutsideWasm + 'static) {
        let (tells, told) = unbounded_channel();
        let watches = watch(client, went.clone(), told, is_left);
        (Self { tells, went }, watches)
    }

    /// Has `answer` given once it is known what became of the change `beside`, which was noted just now.
    /// `send`: its number for the app.
    pub(super) fn add(&self, beside: Beside, send: Option<u64>, answer: Answer) {
        self.tells(beside, send, answer, self.went.missed(), true);
    }

    /// The same for one that was noted in a session before this one.
    pub(super) fn add_again(&self, beside: Beside, send: u64, answer: Answer) {
        self.tells(beside, Some(send), answer, 0, false);
    }

    fn tells(
        &self,
        beside: Beside,
        send: Option<u64>,
        mut answer: Answer,
        missed: usize,
        was_here: bool,
    ) {
        answer.owes_nothing();
        let _ = self.tells.send(Told::Watch(Box::new(Watched {
            beside,
            send,
            answer,
            missed,
            sent: None,
            was_here,
            looks: 0,
            became: None,
        })));
    }

    /// The user has changed `message` again, or thrown the change of it away.
    pub(super) fn is_over(&self, message: &ItemRef) {
        let _ = self.tells.send(Told::Over(message.clone()));
    }

    /// The user has deleted `message`. That does not wait for a change that is just being written, which
    /// is over too ([`Self::add`] may come after this).
    pub(super) fn is_deleted(&self, message: &ItemRef) {
        let _ = self.tells.send(Told::Deleted(message.clone()));
    }
}

async fn watch(
    client: Client,
    went: Went,
    mut told: UnboundedReceiver<Told>,
    is_left: impl Fn(&RoomId) -> bool,
) {
    let mut watched: Vec<Watched> = Vec::new();
    let mut deleted = VecDeque::new();
    let mut pause = SOON;
    loop {
        let news = tokio::select! {
            biased;
            news = told.recv() => Some(news),
            () = rt::sleep(pause), if !watched.is_empty() => None,
        };
        match news {
            Some(Some(news)) => {
                if matches!(news, Told::Watch(_)) {
                    pause = SOON;
                }
                hears(&mut watched, &mut deleted, news, &went);
            }
            // The timelines are gone.
            Some(None) => return,
            None => {
                for one in &mut watched {
                    if is_left(&one.beside.room) {
                        // What waits there goes with the room, and the app forgets the words as well.
                        one.became = Some(Became::Queued);
                    } else {
                        one.look(&client, &went).await;
                    }
                }
                // The store may have taken a while, and the user has gone on.
                while let Ok(news) = told.try_recv() {
                    hears(&mut watched, &mut deleted, news, &went);
                }
                watched = watched.into_iter().filter_map(tell).collect();
                pause = match watched.iter().any(|one| one.looks > 0) {
                    true => HEARD_LOOK,
                    false => (pause * 2).min(LATER),
                };
            }
        }
    }
}

/// `deleted`: the messages that the user deleted last.
fn hears(watched: &mut Vec<Watched>, deleted: &mut VecDeque<ItemRef>, news: Told, went: &Went) {
    match news {
        Told::Watch(one) => {
            // The app may ask twice for the same one. What was seen of it so far still holds.
            let is_known = one.send.is_some() && watched.iter().any(|it| it.send == one.send);
            // (The app asks anew for one if the message was not deleted after all.)
            let is_deleted = one.was_here && deleted.iter().any(|it| one.is_of(it, went));
            if !is_known && !is_deleted {
                watched.push(*one);
            }
        }
        Told::Over(message) => watched.retain(|one| !one.is_of(&message, went)),
        Told::Deleted(message) => {
            watched.retain(|one| !one.is_of(&message, went));
            deleted.push_back(message);
            if deleted.len() > DELETED {
                deleted.pop_front();
            }
        }
    }
}

/// Tells what became of `one`. Gives it back while that is not known.
fn tell(one: Watched) -> Option<Watched> {
    match one.became {
        None => return Some(one),
        Some(Became::Queued) => match one.send {
            Some(send) => one.answer.give(MatrixEvent::EditQueued(send)),
            None => one.answer.done(),
        },
        Some(Became::Dropped) => {
            tracing::warn!("the SDK dropped a change of a message");
            one.answer.refuse(DROPPED.to_owned());
        }
        Some(Became::Unknown) => {
            let mut answer = one.answer;
            answer.not_sent(Why::Unsure);
        }
    }
    None
}

impl Watched {
    /// Whether it is a change of `message`, by whichever of its names.
    fn is_of(&self, message: &ItemRef, went: &Went) -> bool {
        match message {
            ItemRef::Transaction(number) => self.beside.message == number.as_str(),
            ItemRef::Event(id) => {
                let heard = || went.sent_as(&self.beside.message);
                let sent = self.sent.clone().or_else(heard);
                sent.is_some_and(|sent| sent == id.as_str())
            }
        }
    }

    /// Looks once more what became of it.
    async fn look(&mut self, client: &Client, went: &Went) {
        if self.sent.is_none() {
            self.sent = went.sent_as(&self.beside.message);
        }
        // Once it is in neither place it does not come back.
        if self.looks == 0 {
            match place_of(client, &self.beside).await {
                Ok(Place::Beside(sent)) => {
                    self.was_here = true;
                    self.sent = self.sent.take().or(sent);
                    return;
                }
                Ok(Place::Queue) => {
                    self.became = Some(Became::Queued);
                    return;
                }
                Ok(Place::Nowhere) => {}
                Err(err) => {
                    let why = logsafe::kind(&err);
                    tracing::debug!(why = %why, "could not look for a change that is noted");
                    return;
                }
            }
        }
        // What goes out leaves the queue a moment before that is heard. ([`Went`] cannot have forgotten it
        // already: hundreds of others would have to go out since the last look, which was seconds ago.)
        self.looks += 1;
        if went.sent_as(&self.beside.change).is_some() {
            self.became = Some(Became::Queued);
        } else if self.looks > HEARD_LOOKS {
            self.became = Some(self.without_a_trace(went));
        }
    }

    /// What became of it, if nobody has heard that it went out.
    fn without_a_trace(&self, went: &Went) -> Became {
        if went.missed() != self.missed {
            Became::Unknown
        } else if self.sent.is_some() {
            Became::Dropped
        } else if self.was_here {
            // The message was taken out before it went, and its change with it.
            Became::Queued
        } else {
            // It went, or was dropped, while no session was there.
            Became::Unknown
        }
    }
}

enum Place {
    /// Beside the queue, and what the server calls the message, if that has arrived.
    Beside(Option<OwnedEventId>),
    Queue,
    Nowhere,
}

/// Where the change waits, if it does. It is put into the queue before it is taken from beside it, so
/// it cannot be missed between the two looks.
async fn place_of(client: &Client, change: &Beside) -> Result<Place, StoreError> {
    let store = client.state_store();
    let noted = store.load_dependent_queued_requests(&change.room).await?;
    let mut noted = noted.into_iter();
    if let Some(it) = noted.find(|it| *it.own_transaction_id == *change.change) {
        return Ok(Place::Beside(
            it.parent_key.and_then(SentRequestKey::into_event_id),
        ));
    }
    let queue = store.load_send_queue_requests(&change.room).await?;
    // (If the message itself is there it could not be sent, and has got the new text.)
    let is_there = queue
        .iter()
        .any(|it| it.transaction_id == change.change || it.transaction_id == change.message);
    Ok(if is_there {
        Place::Queue
    } else {
        Place::Nowhere
    })
}

#[cfg(test)]
mod tests;
