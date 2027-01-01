//! What a room's send queue holds and no timeline says, as the store has it. An open chat is told of it.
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
//! - Of a vote no timeline says how far it is (`Aggregation::apply_send_state`). It is counted in its poll at
//!   once, as if the others saw it, too.
//!
//! So what the queue holds as refused is shown as refused, whatever the timeline has heard: it comes from
//! here, too ([`AllQueues`]), and is marked in `rooms::refused`. And a poll with a vote that waits is marked
//! like a message with any other change of ours that waits, in `rooms::to_show`.

use std::collections::{BTreeMap, HashSet};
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
pub(in crate::matrix) enum Refused {
    Message(RefusedMessage),
    Change(RefusedChange),
}

/// A message that was refused, or the file that it is about.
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
pub(in crate::matrix) struct UnsentEdit(SerializableEventContent);

impl UnsentEdit {
    pub(in crate::matrix) fn new(content: SerializableEventContent) -> Self {
        Self(content)
    }

    /// `None` if it makes no sense here.
    pub(in crate::matrix) fn content(&self) -> Option<AnyMessageLikeEventContent> {
        self.0.deserialize().ok()
    }
}

/// What the send queue of a room holds and no timeline says.
#[derive(Default)]
pub(in crate::matrix) struct InQueue {
    /// All that was refused, in the order it is in the queue.
    pub(in crate::matrix) refused: Vec<Refused>,
    /// The polls with a vote of ours that waits and was not refused.
    pub(in crate::matrix) votes: HashSet<String>,
}

/// What is in the queue of `room` now. `None`: the store could not be read.
pub(in crate::matrix) async fn in_queue(client: Client, room: OwnedRoomId) -> Option<InQueue> {
    let store = client.state_store();
    let could_not_look = |err: &StoreError| {
        tracing::warn!(why = %logsafe::kind(err), "could not look up what was not sent");
    };
    let queue = store.load_send_queue_requests(&room).await;
    let queue = queue.inspect_err(could_not_look).ok()?;
    let (refused, waiting): (Vec<_>, Vec<_>) =
        queue.into_iter().partition(QueuedRequest::is_wedged);
    let is_file = |one: &QueuedRequest| matches!(one.kind, QueuedRequestKind::MediaUpload { .. });
    // (The thread of a file stands with its message, which waits for the upload.)
    let noted = if refused.iter().any(is_file) {
        let noted = store.load_dependent_queued_requests(&room).await;
        noted.inspect_err(could_not_look).unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut refused: Vec<_> = refused.into_iter().map(|one| what(one, &noted)).collect();
    let waiting = waiting.iter().filter_map(|one| change_of(&one.kind));
    let waiting: HashSet<_> = waiting
        .map(|(kind, event)| (event, discriminant(&kind)))
        .collect();
    for one in &mut refused {
        if let Refused::Change(change) = one {
            let its = (change.event.clone(), discriminant(&change.kind));
            change.another_waits = waiting.contains(&its);
        }
    }
    let votes = (waiting.into_iter()).filter(|(_, kind)| *kind == discriminant(&Kind::Vote));
    let votes = votes.map(|(poll, _)| poll.to_string()).collect();
    Some(InQueue { refused, votes })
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
            let relation = relation_in(&content, extra_content.as_ref());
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

/// The same of anything in the queue.
fn change_of(request: &QueuedRequestKind) -> Option<(Kind, OwnedEventId)> {
    match request {
        QueuedRequestKind::Event {
            content,
            extra_content,
        } => {
            let relation = relation_in(content, extra_content.as_ref())?;
            relation.change(content.raw().1).ok()
        }
        QueuedRequestKind::Redaction { redacts, .. } => Some((Kind::Deletion, redacts.clone())),
        QueuedRequestKind::MediaUpload { .. } => None,
    }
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

/// That of a message in the queue. It may stand `beside` the content.
fn relation_in(
    content: &SerializableEventContent,
    beside: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<Relation> {
    let beside = beside.and_then(|beside| Relation::deserialize(beside.get("m.relates_to")?).ok());
    beside.or_else(|| relation_of(content.raw().0))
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

type Everywhere = BTreeMap<OwnedRoomId, Arc<InQueue>>;

/// What is in the queues, for the chats. A room of which nothing is known (yet) is not in it, and nothing is
/// marked there.
#[derive(Clone, Default)]
pub(in crate::matrix) struct AllQueues(watch::Sender<Everywhere>);

impl AllQueues {
    /// From now on it is `found` in the queue of `room`.
    pub(super) fn tell(&self, room: &RoomId, found: InQueue) {
        self.0.send_if_modified(|rooms| {
            if found.refused.is_empty() && found.votes.is_empty() {
                return rooms.remove(room).is_some();
            }
            // (What was refused counts as news always: it may have been tried again in between.)
            let is_known = rooms.get(room).is_some_and(|before| {
                let all = before.refused.iter().chain(&found.refused);
                all.count() == 0 && before.votes == found.votes
            });
            if !is_known {
                rooms.insert(room.to_owned(), found.into());
            }
            !is_known
        });
    }

    /// Whether such a change of `event` in `room` was refused, as far as is known.
    pub(in crate::matrix) fn refused(&self, room: &RoomId, event: &EventId, kind: &Kind) -> bool {
        let all = self.0.borrow();
        let here = all.get(room).map(|queue| &queue.refused[..]);
        here.unwrap_or_default().iter().any(|one| match one {
            Refused::Change(change) => change.event == event && change.kind == *kind,
            Refused::Message(_) => false,
        })
    }

    /// What is in the queue of `room`, now and from now on.
    pub(in crate::matrix) fn in_room(&self, room: &RoomId) -> QueueHere {
        QueueHere {
            room: room.to_owned(),
            all: self.0.subscribe(),
            known: None,
        }
    }
}

/// What is in the queue of one room.
pub(in crate::matrix) struct QueueHere {
    room: OwnedRoomId,
    all: watch::Receiver<Everywhere>,
    /// What was told last.
    known: Option<Arc<InQueue>>,
}

impl QueueHere {
    /// As it was when it was last looked up. That is done with each change of the queue ([`super::tells`]),
    /// and nobody waits for it here: until the store has answered, it is what was known before.
    pub(in crate::matrix) fn now(&mut self) -> Arc<InQueue> {
        self.look();
        self.known.clone().unwrap_or_default()
    }

    /// Whether something was told since the last look.
    fn look(&mut self) -> bool {
        let now = self.all.borrow_and_update().get(&self.room).cloned();
        let is_new = now.as_ref().map(Arc::as_ptr) != self.known.as_ref().map(Arc::as_ptr);
        self.known = now;
        is_new
    }

    /// Ends when something was told since the last look, maybe at once.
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
    use futures::FutureExt;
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

    fn sends(content: &Value) -> QueuedRequestKind {
        sends_as("m.room.message", content)
    }

    fn sends_as(event_type: &str, content: &Value) -> QueuedRequestKind {
        let raw = Raw::new(content).unwrap().cast_unchecked();
        SerializableEventContent::from_raw(raw, event_type.to_owned()).into()
    }

    /// A client whose store has `requests` in the queue of `room`: their numbers, and whether each was
    /// refused.
    async fn client_with(room: &RoomId, requests: &[(&str, QueuedRequestKind, bool)]) -> Client {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let store = client.state_store();
        for (number, request, is_refused) in requests {
            let now = MilliSecondsSinceUnixEpoch::now();
            let number: OwnedTransactionId = (*number).into();
            let writes =
                store.save_send_queue_request(room, number.clone(), now, request.clone(), 0);
            writes.await.unwrap();
            let wrong = QueueWedgeError::GenericApiError { msg: String::new() };
            let wrong = is_refused.then_some(wrong);
            let marks = store.update_send_queue_request_status(room, &number, wrong);
            marks.await.unwrap();
        }
        client
    }

    fn edit_of(event: &str) -> QueuedRequestKind {
        sends(&json!({ "m.relates_to": { "rel_type": "m.replace", "event_id": event } }))
    }

    fn deletion_of(event: &str) -> QueuedRequestKind {
        QueuedRequestKind::Redaction {
            redacts: event.try_into().unwrap(),
            reason: None,
        }
    }

    /// It was tried again, and it is refused again with the same words. (In a room without anything of the
    /// kind nobody is woken, however much is told.)
    #[tokio::test]
    async fn what_is_refused_again_for_the_same_reason_is_news_and_nothing_is_none() {
        let room = matrix_sdk::ruma::room_id!("!room:localhost");
        let client = client_with(room, &[("1", sends(&json!({ "body": "hello" })), true)]).await;
        let now = async || in_queue(client.clone(), room.to_owned()).await.unwrap();
        let all = AllQueues::default();
        let mut here = all.in_room(room);
        let mut elsewhere = all.in_room(matrix_sdk::ruma::room_id!("!other:localhost"));
        assert!(here.now().refused.is_empty());
        for _ in 0..2 {
            all.tell(room, now().await);
            assert!(here.changed().now_or_never().is_some());
            assert!(here.changed().now_or_never().is_none());
            assert_eq!(here.now().refused.len(), 1);
        }
        let tries_again = client.state_store();
        let tries_again = tries_again.update_send_queue_request_status(room, "1".into(), None);
        tries_again.await.unwrap();
        all.tell(room, now().await);
        assert!(here.changed().now_or_never().is_some());
        assert!(here.now().refused.is_empty());
        all.tell(room, now().await);
        assert!(here.changed().now_or_never().is_none());
        assert!(elsewhere.changed().now_or_never().is_none());
    }

    /// The first poll has two votes of ours that wait, the second one that was refused, the third a reaction
    /// that waits, and the last a vote that waits behind one that was refused. A chat is told once.
    #[tokio::test]
    async fn only_a_vote_that_can_still_go_out_is_said_to_wait() {
        let vote = |poll: &str| {
            let of = json!({ "rel_type": "m.reference", "event_id": poll });
            sends_as(VOTES[0], &json!({ "m.relates_to": of }))
        };
        let of = json!({ "rel_type": "m.annotation", "event_id": "$c:localhost", "key": "yes" });
        let reaction = sends_as("m.reaction", &json!({ "m.relates_to": of }));
        let queue = [
            ("1", vote("$a:localhost"), false),
            ("2", vote("$a:localhost"), false),
            ("3", vote("$b:localhost"), true),
            ("4", reaction, false),
            ("5", vote("$d:localhost"), true),
            ("6", vote("$d:localhost"), false),
        ];
        let room = matrix_sdk::ruma::room_id!("!room:localhost");
        let client = client_with(room, &queue).await;
        let found = in_queue(client.clone(), room.to_owned()).await.unwrap();
        let waiting = ["$a:localhost", "$d:localhost"].map(str::to_owned);
        assert_eq!(found.votes, HashSet::from(waiting));
        let another_waits = found.refused.iter().map(|one| match one {
            Refused::Change(change) => change.another_waits,
            Refused::Message(_) => panic!("it is a vote"),
        });
        assert!(another_waits.eq([false, true]));

        let (all, votes) = (AllQueues::default(), found.votes);
        let mut here = all.in_room(room);
        for is_news in [true, false] {
            let (refused, votes) = (Vec::new(), votes.clone());
            all.tell(room, InQueue { refused, votes });
            assert_eq!(here.changed().now_or_never().is_some(), is_news);
        }
        assert_eq!(here.now().votes, votes);
    }

    #[tokio::test]
    async fn of_a_refused_change_it_is_known_whether_another_one_waits_behind_it() {
        let room = matrix_sdk::ruma::room_id!("!room:localhost");
        let (edit, deletion) = (edit_of("$e:localhost"), deletion_of("$e:localhost"));
        // (The relation may stand beside the content.)
        let mut beside = sends(&json!({ "body": "better" }));
        if let QueuedRequestKind::Event { extra_content, .. } = &mut beside {
            let relation = json!({ "rel_type": "m.replace", "event_id": "$e:localhost" });
            *extra_content = json!({ "m.relates_to": relation }).as_object().cloned();
        }
        for (first, behind, another_waits) in [
            (&edit, &edit, true),
            (&edit, &beside, true),
            (&edit, &edit_of("$other:localhost"), false),
            (&edit, &deletion, false),
            (&edit, &sends(&json!({ "body": "hello" })), false),
            (&deletion, &deletion, true),
            (&deletion, &deletion_of("$other:localhost"), false),
            (&deletion, &edit, false),
        ] {
            let queue = [("1", first.clone(), true), ("2", behind.clone(), false)];
            let client = client_with(room, &queue).await;
            let found = in_queue(client, room.to_owned()).await.unwrap();
            let [Refused::Change(change)] = &found.refused[..] else {
                panic!("it is one change");
            };
            assert_eq!(change.another_waits, another_waits);
        }
    }
}
