//! A change of a message that the server refused, where the timeline does not know of it (which ones those
//! are says [`crate::matrix::held_up`]): it is marked in the chat like any other, and the user can try it
//! again or throw it away.
//!
//! The mark is what the store said last. `Retry` and `Discard` look into the queue themselves.

use matrix_sdk::Room;
use matrix_sdk::ruma::EventId;
use matrix_sdk::send_queue::{LocalEchoContent, SendHandle};

use crate::matrix::SdkResult;
use crate::matrix::held_up::{Kind, RefusedChange, change_in};
use crate::model::{ItemRef, Message, Reaction};

/// Marks what was `refused` at the messages it was for, where the timeline has not done that.
pub(super) fn mark(messages: &mut [Message], refused: &[RefusedChange]) {
    for change in refused {
        let is_it = |message: &&mut Message| match &message.item {
            Some(ItemRef::Event(id)) => *id == change.event.as_str(),
            Some(ItemRef::Transaction(_)) | None => false,
        };
        let Some(message) = messages.iter_mut().find(is_it) else {
            continue;
        };
        let error = match &change.kind {
            Kind::Edit => &mut message.edit_error,
            Kind::Reaction(key) => {
                mark_reaction(&mut message.reactions, key);
                &mut message.reaction_error
            }
            Kind::Vote => &mut message.vote_error,
            Kind::Deletion => continue,
        };
        error.get_or_insert_with(|| change.why.clone());
    }
}

/// Our reaction with this `key` was refused. The timeline may not show it at all.
fn mark_reaction(reactions: &mut Vec<Reaction>, key: &str) {
    let Some(there) = reactions.iter_mut().find(|there| there.key == key) else {
        reactions.push(Reaction {
            key: key.to_owned(),
            count: 1,
            own: true,
            failed: true,
        });
        return;
    };
    there.failed = true;
    if !there.own {
        there.own = true;
        there.count += 1;
    }
}

/// The changes of `event` that were refused, in the send queue of `room`.
pub(super) async fn in_the_queue(
    room: &Room,
    event: &EventId,
) -> anyhow::Result<Vec<(Kind, SendHandle)>> {
    let (waiting, _) = room.send_queue().subscribe().await.sdk()?;
    let refused = waiting.into_iter().filter_map(|one| match one.content {
        LocalEchoContent::Event {
            serialized_event,
            send_handle,
            send_error: Some(_),
        } => {
            let (kind, of) = change_in(&serialized_event)?;
            (of == event).then_some((kind, send_handle))
        }
        LocalEchoContent::Event { .. }
        | LocalEchoContent::React { .. }
        | LocalEchoContent::Redaction { .. } => None,
    });
    Ok(refused.collect())
}
