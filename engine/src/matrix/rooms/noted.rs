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

use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, OwnedTransactionId, TransactionId};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::store::{DependentQueuedRequestKind, StoreError};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::to_send::{HEARD_LOOK, HEARD_LOOKS, Went};
use crate::matrix::MatrixEvent;
use crate::matrix::lanes::{Answer, Why};
use crate::model::ItemRef;
use crate::{logsafe, rt};

/// How long it is until the next look, at first and at most. A message may be on its way for minutes.
const SOON: Duration = Duration::from_millis(50);
const LATER: Duration = Duration::from_secs(2);

/// What is said of a change that was dropped.
const DROPPED: &str = "the message you changed could not be loaded";

/// A change of a message that is noted beside the send queue.
pub(super) struct Beside {
    room: OwnedRoomId,
    /// The message and its change, by their numbers in the queue.
    message: OwnedTransactionId,
    change: OwnedTransactionId,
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
}

enum Told {
    Watch(Box<Watched>),
    /// The user changed the message again, or deleted it: nobody waits for an earlier change.
    Over(ItemRef),
}

/// Watches the changes that are noted beside the send queues.
#[derive(Clone)]
pub(super) struct Noted {
    tells: UnboundedSender<Told>,
    went: Went,
}

impl Noted {
    /// For the queues of `client`, until the task it does that in is stopped. Nothing is said then: the
    /// store has the changes, and they go out in the next session.
    pub(super) fn watch(client: Client, went: Went) -> (Self, rt::JoinHandle<()>) {
        let (tells, told) = unbounded_channel();
        let watches = rt::spawn(watch(client, went.clone(), told));
        (Self { tells, went }, watches)
    }

    /// Has `answer` given once it is known what became of the change `beside`. `send`: its number for
    /// the app.
    pub(super) fn add(&self, beside: Beside, send: Option<u64>, mut answer: Answer) {
        answer.owes_nothing();
        let missed = self.went.missed();
        let _ = self.tells.send(Told::Watch(Box::new(Watched {
            beside,
            send,
            answer,
            missed,
        })));
    }

    /// The user has changed `message` again, or deleted it.
    pub(super) fn is_over(&self, message: &ItemRef) {
        let _ = self.tells.send(Told::Over(message.clone()));
    }
}

async fn watch(client: Client, went: Went, mut told: UnboundedReceiver<Told>) {
    let mut watched: Vec<Box<Watched>> = Vec::new();
    let mut pause = SOON;
    loop {
        let news = tokio::select! {
            biased;
            news = told.recv() => Some(news),
            () = rt::sleep(pause), if !watched.is_empty() => None,
        };
        match news {
            Some(Some(Told::Watch(one))) => {
                watched.push(one);
                pause = SOON;
            }
            Some(Some(Told::Over(message))) => {
                watched.retain(|one| !is_of(one, &message, &went));
            }
            // The timelines are gone.
            Some(None) => return,
            None => {
                pause = (pause * 2).min(LATER);
                let mut waits = Vec::new();
                for one in watched {
                    match became(&client, &went, &one.beside, one.missed).await {
                        Became::StillNoted => waits.push(one),
                        Became::Queued => match one.send {
                            Some(send) => one.answer.give(MatrixEvent::EditQueued(send)),
                            None => one.answer.done(),
                        },
                        Became::Dropped => {
                            tracing::warn!("the SDK dropped a change of a message");
                            one.answer.refuse(DROPPED.to_owned());
                        }
                        Became::Unknown => {
                            let mut answer = one.answer;
                            answer.not_sent(Why::Unsure);
                        }
                    }
                }
                watched = waits;
            }
        }
    }
}

/// Whether `one` is a change of `message`, by whichever of its names.
fn is_of(one: &Watched, message: &ItemRef, went: &Went) -> bool {
    match message {
        ItemRef::Transaction(number) => one.beside.message == number.as_str(),
        ItemRef::Event(id) => {
            let sent = went.sent_as(&one.beside.message);
            sent.is_some_and(|sent| sent == id.as_str())
        }
    }
}

/// What became of a change.
enum Became {
    StillNoted,
    /// It is in the send queue, went out from there, or has nothing to change any more.
    Queued,
    Dropped,
    /// It is in the queue no more, and whether it went out was not heard.
    Unknown,
}

/// `missed`: [`Went::missed`] when it was noted.
async fn became(client: &Client, went: &Went, change: &Beside, missed: usize) -> Became {
    match is_waiting(client, change).await {
        Ok(Some(became)) => return became,
        Ok(None) => {}
        Err(err) => {
            tracing::debug!(why = %logsafe::kind(&err), "could not look for a change that is noted");
            return Became::StillNoted;
        }
    }
    // It is in neither place. What goes out leaves the queue a moment before that is heard.
    for _ in 0..HEARD_LOOKS {
        if went.sent_as(&change.change).is_some() {
            return Became::Queued;
        }
        rt::sleep(HEARD_LOOK).await;
    }
    if went.missed() != missed {
        Became::Unknown
    } else if went.sent_as(&change.message).is_some() {
        Became::Dropped
    } else {
        // The message was taken out before it went, and its change with it.
        Became::Queued
    }
}

/// Where the change waits, if it does. It is put into the queue before it is taken from beside it, so
/// it cannot be missed between the two looks.
async fn is_waiting(client: &Client, change: &Beside) -> Result<Option<Became>, StoreError> {
    let store = client.state_store();
    let noted = store.load_dependent_queued_requests(&change.room).await?;
    if noted
        .iter()
        .any(|it| *it.own_transaction_id == *change.change)
    {
        return Ok(Some(Became::StillNoted));
    }
    let queue = store.load_send_queue_requests(&change.room).await?;
    // (If the message itself is there it could not be sent, and has got the new text.)
    let is_there = queue
        .iter()
        .any(|it| it.transaction_id == change.change || it.transaction_id == change.message);
    Ok(is_there.then_some(Became::Queued))
}
