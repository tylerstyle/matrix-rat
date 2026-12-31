//! What the app is told of each room from whose send queue nothing goes out: why, and where the
//! message is about which the user has to decide ([`MatrixEvent::QueueWaits`]).
//!
//! The owner of the queues knows the reason for every room ([`super::outbox`]), and an open chat marks
//! what waits in it (`rooms::to_show`). But a chat is one conversation, and a room has one queue for
//! all of them. Something that was refused in a thread also holds up what is written in the room, where
//! nobody sees it. So its place is looked up in the store, and the message box can say it and lead there.

use std::collections::BTreeMap;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId, OwnedTransactionId, RoomId};
use matrix_sdk_base::store::{
    DependentQueuedRequest, DependentQueuedRequestKind, QueuedRequest, QueuedRequestKind,
};
use serde::Deserialize;

use super::outbox::{Outbox, Why, WhyNow};
use super::{MatrixEvent, MatrixEventTx};
use crate::model::ItemRef;
use crate::{logsafe, rt};

/// After this long it is looked up once more what was refused, if the store did not say it.
const AGAIN: Duration = Duration::from_secs(5);

/// Why nothing goes out of the send queue of a room now, where the user is told.
#[derive(Clone, PartialEq, Eq)]
pub enum HeldUp {
    NoConnection,
    /// Something could not be sent, and is tried again in a moment.
    TriesAgain,
    /// Before anything goes out it is looked up who is to be able to read it.
    Checking,
    /// Something was refused, and goes out only if the user tries it again. `None`: the store does not
    /// say what. It could not be read, or the user has just decided about it and the owner of the queues
    /// has not looked yet. It is looked up again then.
    NotSent(Option<NotSent>),
}

/// (By hand: no ids.)
impl std::fmt::Debug for HeldUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoConnection => "NoConnection",
            Self::TriesAgain => "TriesAgain",
            Self::Checking => "Checking",
            Self::NotSent(None) => "NotSent",
            Self::NotSent(Some(it)) if it.thread.is_none() => "NotSent(in the room)",
            Self::NotSent(Some(_)) => "NotSent(in a thread)",
        })
    }
}

/// Where the user finds what was not sent.
#[derive(Clone, PartialEq, Eq)]
pub struct NotSent {
    /// The first message of the thread it is in, `None` for the room itself. (Of a change of a message
    /// that is not known here it is not known either, and the room is said.)
    pub thread: Option<String>,
    /// The message. For an edit, a deletion or a reaction the one that it was for: it is marked there.
    pub item: ItemRef,
}

/// (By hand: no ids.)
impl std::fmt::Debug for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotSent")
            .field("in_a_thread", &self.thread.is_some())
            .field("item", &self.item)
            .finish()
    }
}

/// Tells the app of each room why nothing goes out of it, for as long as it is let.
pub(super) async fn tells(client: Client, outbox: Outbox, events: MatrixEventTx) {
    let mut reasons = outbox.all_reasons();
    let mut told: BTreeMap<OwnedRoomId, (WhyNow, HeldUp)> = BTreeMap::new();
    let tell = |room: &OwnedRoomId, held_up| {
        let _ = events.send(MatrixEvent::QueueWaits {
            room_id: room.to_string(),
            held_up,
        });
    };
    loop {
        let now = reasons.now();
        told.retain(|room, _| {
            let still = now.contains_key(room);
            if !still {
                tell(room, None);
            }
            still
        });
        for (room, reason) in now {
            let before = told.get(&room);
            let is_known = |(was, held_up): &(WhyNow, HeldUp)| {
                *was == reason && *held_up != HeldUp::NotSent(None)
            };
            if before.is_some_and(is_known) {
                continue;
            }
            let held_up = match reason.why {
                Why::NoConnection => HeldUp::NoConnection,
                Why::Again { .. } => HeldUp::TriesAgain,
                Why::Checking => HeldUp::Checking,
                Why::Earlier => HeldUp::NotSent(first_refused(&client, &room).await),
            };
            if before.is_none_or(|(_, was)| *was != held_up) {
                tell(&room, Some(held_up.clone()));
            }
            told.insert(room, (reason, held_up));
        }
        let is_unknown = |(_, held_up): &(WhyNow, HeldUp)| *held_up == HeldUp::NotSent(None);
        tokio::select! {
            () = reasons.changed() => {}
            () = rt::sleep(AGAIN), if told.values().any(is_unknown) => {}
        }
    }
}

/// The first in the send queue of `room` that was refused: nothing goes out before the user has
/// decided about it.
async fn first_refused(client: &Client, room: &RoomId) -> Option<NotSent> {
    let store = client.state_store();
    let could_not_look = |err: &matrix_sdk::StoreError| {
        tracing::warn!(why = %logsafe::kind(err), "could not look up what was not sent");
    };
    let queue = store.load_send_queue_requests(room).await;
    let queue = queue.inspect_err(could_not_look).ok()?;
    let refused = queue.into_iter().find(QueuedRequest::is_wedged)?;
    let (relation, item) = match refused.kind {
        QueuedRequestKind::Event {
            content,
            extra_content,
        } => {
            let beside = extra_content.and_then(|beside| {
                let relation = beside.get("m.relates_to")?;
                serde_json::from_value(relation.clone()).ok()
            });
            let relation = beside.or_else(|| relation_of(content.raw().0));
            (relation, refused.transaction_id)
        }
        // (The thread of a file stands with its message, which waits for the upload.)
        QueuedRequestKind::MediaUpload { related_to, .. } => {
            let noted = store.load_dependent_queued_requests(room).await;
            let noted = noted.inspect_err(could_not_look).unwrap_or_default();
            (relation_of_file(noted, &related_to), related_to)
        }
        QueuedRequestKind::Redaction { redacts, .. } => {
            return Some(change_of(client, room, redacts).await);
        }
    };
    Some(match relation {
        Some(Relation {
            rel_type: Some(kind),
            event_id: Some(event),
        }) => match kind.as_str() {
            "m.thread" => NotSent {
                thread: Some(event.to_string()),
                item: ItemRef::Transaction(item.to_string()),
            },
            // It is an edit, a reaction or a vote.
            _ => change_of(client, room, event).await,
        },
        Some(_) | None => NotSent {
            thread: None,
            item: ItemRef::Transaction(item.to_string()),
        },
    })
}

/// What a message says of the one it belongs to.
#[derive(Deserialize)]
struct Relation {
    rel_type: Option<String>,
    event_id: Option<OwnedEventId>,
}

fn relation_of(content: &Raw<AnyMessageLikeEventContent>) -> Option<Relation> {
    content.get_field("m.relates_to").ok()?
}

fn relation_of_file(
    noted: Vec<DependentQueuedRequest>,
    file: &OwnedTransactionId,
) -> Option<Relation> {
    noted.into_iter().find_map(|one| match one.kind {
        DependentQueuedRequestKind::FinishUpload { extra_content, .. }
            if *one.own_transaction_id == **file =>
        {
            let relation = extra_content?.get("m.relates_to")?.clone();
            serde_json::from_value(relation).ok()
        }
        DependentQueuedRequestKind::FinishUpload { .. }
        | DependentQueuedRequestKind::UploadFileOrThumbnail { .. }
        | DependentQueuedRequestKind::EditEvent { .. }
        | DependentQueuedRequestKind::RedactEventWithReason { .. }
        | DependentQueuedRequestKind::ReactEvent { .. } => None,
    })
}

/// A change of `event`, which was not sent.
async fn change_of(client: &Client, room: &RoomId, event: OwnedEventId) -> NotSent {
    NotSent {
        thread: thread_of(client, room, &event).await,
        item: ItemRef::Event(event.into()),
    }
}

/// The thread that `event` is in, if that is known without asking the server.
async fn thread_of(client: &Client, room: &RoomId, event: &EventId) -> Option<String> {
    let (cache, _drop_handles) = client.event_cache()?.room(room).await.ok()?;
    let event = cache.find_event(event).await.ok()??;
    let content = event.raw().get_field::<Raw<_>>("content").ok()??;
    let relation = relation_of(&content)?;
    (relation.rel_type.as_deref() == Some("m.thread"))
        .then_some(relation.event_id)?
        .map(Into::into)
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk_base::store::{QueueWedgeError, SerializableEventContent};

    use super::*;
    use crate::matrix::matrix_event_channel;
    use crate::matrix::outbox::{ByHand, Input};

    const ROOM: &str = "!room:localhost";

    /// The store did not say it at first, as if it could not be read. Nothing else happens in the room
    /// that would have anybody look again.
    #[tokio::test(start_paused = true)]
    async fn what_was_refused_is_looked_up_again_if_the_store_did_not_say_it() {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let session = ByHand::quick();
        session.comes_back();
        let room: OwnedRoomId = ROOM.try_into().unwrap();
        session.hears(Input::Refused(room.clone()));
        let (tells, mut told) = matrix_event_channel();
        let telling = rt::spawn(super::tells(client.clone(), session.outbox(), tells));
        let mut next = async || match told.recv().await.unwrap() {
            MatrixEvent::QueueWaits { held_up, .. } => held_up,
            other => panic!("{other:?}"),
        };
        assert_eq!(next().await, Some(HeldUp::NotSent(None)));

        let words = RoomMessageEventContent::text_plain("hello");
        let words = SerializableEventContent::new(&words.into()).unwrap();
        let store = client.state_store();
        let now = matrix_sdk::ruma::MilliSecondsSinceUnixEpoch::now();
        let writes = store.save_send_queue_request(&room, "1".into(), now, words.into(), 0);
        writes.await.unwrap();
        let wrong = QueueWedgeError::GenericApiError { msg: String::new() };
        let marks = store.update_send_queue_request_status(&room, "1".into(), Some(wrong));
        marks.await.unwrap();
        let there = NotSent {
            thread: None,
            item: ItemRef::Transaction("1".to_owned()),
        };
        let found = rt::timeout(Duration::from_secs(60), next()).await;
        assert_eq!(found.unwrap(), Some(HeldUp::NotSent(Some(there))));
        telling.abort();
    }
}
