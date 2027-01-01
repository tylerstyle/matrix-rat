//! What the server refused of a room's send queue, as the store has it. An open chat is told of it.
//!
//! The timeline of the SDK marks what was refused, but not all of it (matrix-sdk 0.21.0, and its ui):
//!
//! - A message, a file or a deletion may be refused before the timeline is told that there is one: the SDK
//!   wakes the task that sends before it announces what it has to send. The timeline knows nothing then
//!   that could have failed. It shows it a moment later, as on its way, and for good (`send_serialized`,
//!   `redact`, `send_attachment_impl`). Here a room is off until that is announced. So it happens only right
//!   behind another message, for which the room is still on.
//! - A timeline that is behind with the news of a queue misses some of them (`room_send_queue_update_task`).
//! - An edit of a message that was just being sent waits beside the queue, and gets into it once the message
//!   is out. A timeline that is open is not told of it.
//! - A reaction to such a message it is told of. But it loses it if a sync brings the message before the
//!   server has answered the request that sent it (`update_event_send_state`).
//! - Of a vote no timeline says how far it is (`Aggregation::apply_send_state`).
//!
//! So what the queue holds as refused is shown as refused, whatever the timeline has heard: it comes from
//! here, too ([`AllRefused`]), and is marked in `rooms::refused`.

use std::collections::BTreeMap;
use std::mem::discriminant;
use std::sync::Arc;

use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId, OwnedTransactionId, RoomId};
use matrix_sdk::{Client, StoreError};
use matrix_sdk_base::store::{
    DependentQueuedRequest, DependentQueuedRequestKind, QueuedRequest, QueuedRequestKind,
    SerializableEventContent,
};
use serde::Deserialize;
use tokio::sync::watch;

use crate::logsafe;
use crate::matrix::upload::{failure_reason, file_gone};

/// Something that was refused. (No `Debug` on purpose, as of the others here: it names messages.)
#[derive(Clone, PartialEq, Eq)]
pub(in crate::matrix) enum Refused {
    Message(RefusedMessage),
    Change(RefusedChange),
}

/// A message that was refused, or the file that it is about.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::matrix) struct RefusedMessage {
    /// That of the message in the queue. (A file and its small version have others of their own.)
    pub(in crate::matrix) number: OwnedTransactionId,
    /// The first message of the thread that it is in.
    pub(in crate::matrix) thread: Option<OwnedEventId>,
    /// For the user, in a few words.
    pub(in crate::matrix) why: String,
    /// The file is gone, and to try it again is no use.
    pub(in crate::matrix) is_lost: bool,
}

/// A change of a message that was refused.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::matrix) struct RefusedChange {
    /// The message that it was for.
    pub(in crate::matrix) event: OwnedEventId,
    pub(in crate::matrix) kind: Kind,
    /// For an edit what it says: the user sees it before it is tried again or thrown away.
    pub(in crate::matrix) edit: Option<UnsentEdit>,
    /// For the user, in a few words.
    pub(in crate::matrix) why: String,
    /// Behind it waits another one of this kind for the message.
    pub(in crate::matrix) another_waits: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::matrix) enum Kind {
    Edit,
    Vote,
    /// With this key.
    Reaction(String),
    Deletion,
}

/// What an edit says that was refused, as it is in the send queue.
#[derive(Clone)]
pub(in crate::matrix) struct UnsentEdit(Arc<SerializableEventContent>);

impl UnsentEdit {
    pub(in crate::matrix) fn new(content: SerializableEventContent) -> Self {
        Self(Arc::new(content))
    }

    /// `None` if it makes no sense here.
    pub(in crate::matrix) fn content(&self) -> Option<AnyMessageLikeEventContent> {
        self.0.deserialize().ok()
    }
}

impl PartialEq for UnsentEdit {
    fn eq(&self, other: &Self) -> bool {
        let ((ours, our_type), (theirs, their_type)) = (self.0.raw(), other.0.raw());
        our_type == their_type && ours.json().get() == theirs.json().get()
    }
}

impl Eq for UnsentEdit {}

/// All that was refused in `room`, in the order it is in the queue. `None`: the store could not be read.
pub(super) async fn refused_in(client: &Client, room: &RoomId) -> Option<Vec<Refused>> {
    let store = client.state_store();
    let could_not_look = |err: &StoreError| {
        tracing::warn!(why = %logsafe::kind(err), "could not look up what was not sent");
    };
    let queue = store.load_send_queue_requests(room).await;
    let queue = queue.inspect_err(could_not_look).ok()?;
    let (refused, waiting): (Vec<_>, Vec<_>) =
        queue.into_iter().partition(QueuedRequest::is_wedged);
    let is_file = |one: &QueuedRequest| matches!(one.kind, QueuedRequestKind::MediaUpload { .. });
    // (The thread of a file stands with its message, which waits for the upload.)
    let noted = if refused.iter().any(is_file) {
        let noted = store.load_dependent_queued_requests(room).await;
        noted.inspect_err(could_not_look).unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut refused: Vec<_> = refused.into_iter().map(|one| what(one, &noted)).collect();
    let changes = refused.iter_mut().filter_map(|one| match one {
        Refused::Change(change) => Some(change),
        Refused::Message(_) => None,
    });
    for change in changes {
        let is_another = |one: &QueuedRequest| {
            matches!(what(one.clone(), &[]), Refused::Change(another)
                if another.event == change.event
                    && discriminant(&another.kind) == discriminant(&change.kind))
        };
        change.another_waits = waiting.iter().any(is_another);
    }
    Some(refused)
}

fn what(refused: QueuedRequest, noted: &[DependentQueuedRequest]) -> Refused {
    let error = refused.error.map(matrix_sdk::Error::from);
    let why = error.as_ref().map(failure_reason).unwrap_or_default();
    let is_lost = error.as_ref().is_some_and(file_gone);
    let (relation, number, content) = match refused.kind {
        QueuedRequestKind::Event {
            content,
            extra_content,
        } => {
            let beside = extra_content.and_then(|beside| {
                let relation = beside.get("m.relates_to")?;
                serde_json::from_value(relation.clone()).ok()
            });
            let relation = beside.or_else(|| relation_of(content.raw().0));
            (relation, refused.transaction_id, Some(content))
        }
        QueuedRequestKind::MediaUpload { related_to, .. } => {
            let relation = relation_of_file(noted, &related_to);
            (relation, related_to, None)
        }
        QueuedRequestKind::Redaction { redacts, .. } => {
            return Refused::Change(RefusedChange {
                event: redacts,
                kind: Kind::Deletion,
                edit: None,
                why,
                another_waits: false,
            });
        }
    };
    let message = |thread, why| {
        Refused::Message(RefusedMessage {
            number,
            thread,
            why,
            is_lost,
        })
    };
    let Some(relation) = relation else {
        return message(None, why);
    };
    let event_type = content.as_ref().map_or("", |content| content.raw().1);
    match relation.change(event_type) {
        Ok((kind, event)) => {
            let edit = content.filter(|_| kind == Kind::Edit).map(UnsentEdit::new);
            Refused::Change(RefusedChange {
                event,
                kind,
                edit,
                why,
                another_waits: false,
            })
        }
        Err(relation) => message(relation.thread(), why),
    }
}

/// Which change of which message `content` is, if it is one.
pub(in crate::matrix) fn change_in(
    content: &SerializableEventContent,
) -> Option<(Kind, OwnedEventId)> {
    let (raw, event_type) = content.raw();
    relation_of(raw)?.change(event_type).ok()
}

const THREAD: &str = "m.thread";
/// What a vote is sent as, and what it is called in the specification.
const VOTES: [&str; 2] = ["org.matrix.msc3381.poll.response", "m.poll.response"];

/// What a message says of the one it belongs to.
#[derive(Deserialize)]
pub(super) struct Relation {
    rel_type: Option<String>,
    event_id: Option<OwnedEventId>,
    key: Option<String>,
}

impl Relation {
    /// The first message of the thread, if it is in one.
    pub(super) fn thread(self) -> Option<OwnedEventId> {
        (self.rel_type.as_deref() == Some(THREAD)).then_some(self.event_id)?
    }

    /// Which change of which message it is, for what is sent as an `event_type`. Gives back that of a
    /// message, which may be in a thread, or answer another. What belongs to a message in a way that is
    /// not known here is one, too: it must not be tried again or thrown away as a change of that other one.
    fn change(self, event_type: &str) -> Result<(Kind, OwnedEventId), Self> {
        let kind = match (self.rel_type.as_deref(), &self.key) {
            (Some("m.replace"), _) => Kind::Edit,
            (Some("m.annotation"), Some(key)) => Kind::Reaction(key.clone()),
            (Some("m.reference"), _) if VOTES.contains(&event_type) => Kind::Vote,
            _ => return Err(self),
        };
        match self.event_id {
            Some(event) => Ok((kind, event)),
            None => Err(self),
        }
    }
}

pub(super) fn relation_of(content: &Raw<AnyMessageLikeEventContent>) -> Option<Relation> {
    content.get_field("m.relates_to").ok()?
}

fn relation_of_file(
    noted: &[DependentQueuedRequest],
    file: &OwnedTransactionId,
) -> Option<Relation> {
    noted.iter().find_map(|one| match &one.kind {
        DependentQueuedRequestKind::FinishUpload { extra_content, .. }
            if *one.own_transaction_id == **file =>
        {
            let relation = extra_content.as_ref()?.get("m.relates_to")?.clone();
            serde_json::from_value(relation).ok()
        }
        DependentQueuedRequestKind::FinishUpload { .. }
        | DependentQueuedRequestKind::UploadFileOrThumbnail { .. }
        | DependentQueuedRequestKind::EditEvent { .. }
        | DependentQueuedRequestKind::RedactEventWithReason { .. }
        | DependentQueuedRequestKind::ReactEvent { .. } => None,
    })
}

type Everywhere = BTreeMap<OwnedRoomId, Arc<[Refused]>>;

/// What was refused, for the chats. A room of which nothing is known (yet) is not in it, and nothing is
/// marked there.
#[derive(Clone)]
pub(in crate::matrix) struct AllRefused(watch::Sender<Everywhere>);

impl Default for AllRefused {
    fn default() -> Self {
        Self(watch::channel(Everywhere::default()).0)
    }
}

impl AllRefused {
    /// From now on it is `refused` in `room`.
    pub(super) fn tell(&self, room: &RoomId, refused: Vec<Refused>) {
        self.0.send_if_modified(|all| {
            if all.get(room).map_or(&[][..], |told| told) == refused {
                return false;
            }
            if refused.is_empty() {
                all.remove(room);
            } else {
                all.insert(room.to_owned(), refused.into());
            }
            true
        });
    }

    /// Whether such a change of `event` in `room` was refused, as far as is known.
    pub(in crate::matrix) fn has(&self, room: &RoomId, event: &EventId, kind: &Kind) -> bool {
        let all = self.0.borrow();
        let mut here = all.get(room).into_iter().flat_map(|here| here.iter());
        here.any(|one| match one {
            Refused::Change(change) => change.event == event && change.kind == *kind,
            Refused::Message(_) => false,
        })
    }

    /// What was refused in `room`, now and from now on.
    pub(in crate::matrix) fn in_room(&self, room: &RoomId) -> RefusedHere {
        RefusedHere {
            room: room.to_owned(),
            all: self.0.subscribe(),
            known: None,
        }
    }
}

/// What was refused in one room.
pub(in crate::matrix) struct RefusedHere {
    room: OwnedRoomId,
    all: watch::Receiver<Everywhere>,
    /// What was known last.
    known: Option<Arc<[Refused]>>,
}

impl RefusedHere {
    /// As the queue has it at this moment, where something is known to be refused. That was looked up a
    /// while ago, and the user may have tried it again or thrown it away since. (The store is asked for no
    /// other room. If it cannot be read, it is what is known.)
    pub(in crate::matrix) async fn now(&mut self, client: &Client) -> Arc<[Refused]> {
        self.look();
        let Some(known) = self.known.clone() else {
            return Arc::default();
        };
        let now = refused_in(client, &self.room).await;
        now.map_or(known, Into::into)
    }

    /// Whether something else is known than last.
    fn look(&mut self) -> bool {
        let now = self.all.borrow_and_update().get(&self.room).cloned();
        let is_new = now != self.known;
        self.known = now;
        is_new
    }

    /// Ends when something else is known than last, maybe at once.
    pub(in crate::matrix) async fn changed(&mut self) {
        while !self.look() {
            if self.all.changed().await.is_err() {
                // Nobody is left who could say something.
                std::future::pending::<()>().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
    use matrix_sdk_base::store::QueueWedgeError;
    use serde_json::{Value, json};

    use super::*;

    /// What the queue says of a request with this `relation` that was refused.
    fn refused(event_type: &str, relation: Value) -> Refused {
        let content = json!({ "body": "hello", "m.relates_to": relation });
        let raw = Raw::new(&content).unwrap().cast_unchecked();
        let content = SerializableEventContent::from_raw(raw, event_type.to_owned());
        let request = QueuedRequest {
            kind: content.into(),
            transaction_id: "1".into(),
            error: Some(QueueWedgeError::GenericApiError { msg: String::new() }),
            priority: 0,
            created_at: MilliSecondsSinceUnixEpoch::now(),
        };
        what(request, &[])
    }

    /// Something else may belong to a message in its own way, of which this version knows nothing. If the
    /// user decides about that message, it stays where it is.
    #[test]
    fn only_what_is_known_to_change_a_message_is_a_change_of_it() {
        const TEXT: &str = "m.room.message";
        let to = |rel_type: &str| json!({ "rel_type": rel_type, "event_id": "$e:localhost" });
        let mut reaction = to("m.annotation");
        reaction["key"] = "yes".into();
        for (event_type, relation, kind) in [
            (TEXT, to("m.replace"), Kind::Edit),
            ("m.reaction", reaction, Kind::Reaction("yes".to_owned())),
            (VOTES[0], to("m.reference"), Kind::Vote),
        ] {
            let Refused::Change(change) = refused(event_type, relation) else {
                panic!("{event_type} is a change");
            };
            assert!(change.kind == kind && change.event == "$e:localhost");
            assert_eq!(change.edit.is_some(), kind == Kind::Edit);
        }
        for (event_type, relation) in [
            (TEXT, to("m.thread")),
            (TEXT, to("m.reference")),
            (TEXT, to("org.example.something")),
            ("m.reaction", to("m.annotation")),
            (TEXT, json!({ "rel_type": "m.replace" })),
            (
                TEXT,
                json!({ "m.in_reply_to": { "event_id": "$e:localhost" } }),
            ),
        ] {
            let Refused::Message(message) = refused(event_type, relation.clone()) else {
                panic!("{relation} is taken for a change");
            };
            assert_eq!(message.thread.is_some(), relation["rel_type"] == THREAD);
        }
    }

    /// A client with a store of its own, and what puts a request into the queue of `room` there.
    async fn client_with(room: &RoomId, requests: &[(&str, Value, bool)]) -> Client {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let store = client.state_store();
        for (number, content, is_refused) in requests {
            let raw = Raw::new(content).unwrap().cast_unchecked();
            let content = SerializableEventContent::from_raw(raw, "m.room.message".to_owned());
            let now = MilliSecondsSinceUnixEpoch::now();
            let number: OwnedTransactionId = (*number).into();
            let writes =
                store.save_send_queue_request(room, number.clone(), now, content.into(), 0);
            writes.await.unwrap();
            let wrong = QueueWedgeError::GenericApiError { msg: String::new() };
            let wrong = is_refused.then_some(wrong);
            let marks = store.update_send_queue_request_status(room, &number, wrong);
            marks.await.unwrap();
        }
        client
    }

    fn edit_of(event: &str) -> Value {
        json!({ "m.relates_to": { "rel_type": "m.replace", "event_id": event } })
    }

    /// Nobody is told of what the user has decided about since. And where nothing is known to be refused,
    /// the store is not asked: that is so in nearly every room, with every change of it.
    #[tokio::test]
    async fn a_chat_is_told_what_is_refused_at_this_moment_and_only_where_something_is() {
        let room = matrix_sdk::ruma::room_id!("!room:localhost");
        let client = client_with(room, &[("1", json!({ "body": "hello" }), true)]).await;
        let all = AllRefused::default();
        let mut here = all.in_room(room);
        assert!(here.now(&client).await.is_empty());

        all.tell(room, refused_in(&client, room).await.unwrap());
        assert_eq!(here.now(&client).await.len(), 1);

        let store = client.state_store();
        let tries_again = store.update_send_queue_request_status(room, "1".into(), None);
        tries_again.await.unwrap();
        assert!(here.now(&client).await.is_empty());
    }

    #[tokio::test]
    async fn of_a_refused_change_it_is_known_whether_another_one_waits_behind_it() {
        let room = matrix_sdk::ruma::room_id!("!room:localhost");
        for (behind, another_waits) in [
            (edit_of("$e:localhost"), true),
            (edit_of("$other:localhost"), false),
            (json!({ "body": "hello" }), false),
        ] {
            let queue = [("1", edit_of("$e:localhost"), true), ("2", behind, false)];
            let client = client_with(room, &queue).await;
            let refused = refused_in(&client, room).await.unwrap();
            let [Refused::Change(change)] = &refused[..] else {
                panic!("it is one change");
            };
            assert_eq!(change.another_waits, another_waits);
        }
    }
}
