//! Votes of ours that wait in the room's send queue.
//!
//! The timeline of the SDK counts such a vote in its poll at once, as if the others saw it, too, and says
//! nowhere how far it is (matrix-sdk-ui 0.21.0, `Aggregation::apply_send_state`). So the queue is looked
//! up for it, and the poll is marked like a message with any other change of ours that waits.
//!
//! That is done by the same rule as for these ([`super::to_show::mark_held`]): only while nothing goes out of the
//! room. Nearly every vote is gone in a moment, and nothing is said of it. What the server refused does
//! not wait, see [`super::refused`].

use std::collections::HashSet;

use matrix_sdk::ruma::RoomId;
use matrix_sdk::{Client, StoreError};
use matrix_sdk_base::store::QueuedRequestKind;

use crate::logsafe;
use crate::matrix::held_up::{Kind, change_in};
use crate::model::{ItemRef, Message};

/// The polls with a vote of ours that waits, as it was when that was last looked up. (No `Debug` on
/// purpose: it names them.)
#[derive(Default)]
pub(super) struct Votes(HashSet<String>);

impl Votes {
    /// Marks the polls among the `messages` of `room` in which a vote of ours waits. `waits`: nothing goes
    /// out of the room now.
    pub(super) async fn mark(
        &mut self,
        client: &Client,
        room: &RoomId,
        messages: &mut [Message],
        waits: bool,
    ) {
        if !waits {
            self.0.clear();
            return;
        }
        // (The store is asked with every change of the room. So only where there is something to mark.)
        if !messages.iter().any(|message| message.poll.is_some()) {
            return;
        }
        match waiting_in(client, room).await {
            Ok(polls) => self.0 = polls,
            // What was known stays.
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not look up which votes wait");
            }
        }
        for message in messages {
            if let (Some(_), Some(ItemRef::Event(poll))) = (&message.poll, &message.item) {
                message.waits.vote = self.0.contains(poll);
            }
        }
    }
}

/// The polls for which a vote is in the send queue of `room`, and was not refused.
async fn waiting_in(client: &Client, room: &RoomId) -> Result<HashSet<String>, StoreError> {
    let queue = client.state_store().load_send_queue_requests(room);
    let waiting = queue.await?.into_iter().filter(|one| !one.is_wedged());
    let votes = waiting.filter_map(|one| match one.kind {
        QueuedRequestKind::Event { content, .. } => match change_in(&content)? {
            (Kind::Vote, poll) => Some(poll.to_string()),
            (Kind::Edit | Kind::Reaction(_) | Kind::Deletion, _) => None,
        },
        QueuedRequestKind::MediaUpload { .. } | QueuedRequestKind::Redaction { .. } => None,
    });
    Ok(votes.collect())
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
    use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
    use matrix_sdk::ruma::events::reaction::ReactionEventContent;
    use matrix_sdk::ruma::events::relation::Annotation;
    use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, room_id};
    use matrix_sdk_base::store::{QueueWedgeError, SerializableEventContent};

    use super::*;
    use crate::model::PollInfo;

    const POLLS: [&str; 4] = [
        "$a:localhost",
        "$b:localhost",
        "$c:localhost",
        "$d:localhost",
    ];

    fn vote(poll: OwnedEventId) -> AnyMessageLikeEventContent {
        UnstablePollResponseEventContent::new(vec!["one".to_owned()], poll).into()
    }

    fn reaction(poll: OwnedEventId) -> AnyMessageLikeEventContent {
        ReactionEventContent::new(Annotation::new(poll, "yes".to_owned())).into()
    }

    /// Which of the polls are said to have a vote that waits.
    async fn marked(votes: &mut Votes, client: &Client, room: &RoomId, waits: bool) -> Vec<bool> {
        let mut messages = POLLS.map(|poll| Message {
            item: Some(ItemRef::Event(poll.to_owned())),
            poll: Some(PollInfo::default()),
            ..Message::default()
        });
        votes.mark(client, room, &mut messages, waits).await;
        messages.iter().map(|message| message.waits.vote).collect()
    }

    /// The first poll has a vote of ours that waits, the second one that was refused, the third a reaction
    /// that waits, and the last nothing.
    #[tokio::test]
    async fn only_a_vote_that_can_still_go_out_waits_and_no_mark_goes_as_the_store_cannot_be_read()
    {
        let folder = crate::matrix::test_folder("votes-that-wait");
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.sqlite_store(&folder, None).build().await.unwrap();
        let room = room_id!("!room:localhost");
        let store = client.state_store();
        let of = |n: usize| OwnedEventId::try_from(POLLS[n]).unwrap();
        for (number, content) in [
            ("1", vote(of(0))),
            ("2", vote(of(1))),
            ("3", reaction(of(2))),
        ] {
            let content = SerializableEventContent::new(&content).unwrap();
            let now = MilliSecondsSinceUnixEpoch::now();
            let writes = store.save_send_queue_request(room, number.into(), now, content.into(), 0);
            writes.await.unwrap();
        }
        let wrong = QueueWedgeError::GenericApiError { msg: String::new() };
        let marks = store.update_send_queue_request_status(room, "2".into(), Some(wrong));
        marks.await.unwrap();

        let (none, first) = ([false; 4], [true, false, false, false]);
        let mut votes = Votes::default();
        assert_eq!(marked(&mut votes, &client, room, false).await, none);
        assert_eq!(marked(&mut votes, &client, room, true).await, first);
        store.close().await.unwrap();
        assert_eq!(marked(&mut votes, &client, room, true).await, first);
        assert_eq!(marked(&mut votes, &client, room, false).await, none);
        drop(client);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
