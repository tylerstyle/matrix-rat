//! A change of a message that the server refused, where the timeline does not know of it (which ones those
//! are says [`crate::matrix::held_up`]): it is marked in the chat like any other, an edit is shown over the
//! message, and the user can try it again or throw it away.
//!
//! The mark is what the store said last. `Retry` and `Discard` look into the queue themselves.

use std::collections::HashSet;

use matrix_sdk::Room;
use matrix_sdk::ruma::{EventId, OwnedUserId, UserId};
use matrix_sdk::send_queue::{LocalEchoContent, SendHandle};

use crate::matrix::SdkResult;
use crate::matrix::held_up::{Kind, RefusedChange, change_in};
use crate::model::{ItemRef, Message, Reaction};
use crate::text::sanitize_line;

/// Marks what was `refused` at the messages it was for, where the timeline has not done that. `own`: who we
/// are.
pub(super) fn mark(
    messages: &mut [Message],
    refused: &[RefusedChange],
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    for change in refused {
        let is_it = |message: &&mut Message| match &message.item {
            Some(ItemRef::Event(id)) => *id == change.event.as_str(),
            Some(ItemRef::Transaction(_)) | None => false,
        };
        let Some(message) = messages.iter_mut().find(is_it) else {
            continue;
        };
        let error = match &change.kind {
            Kind::Edit => {
                // (One that the timeline knows it shows itself, and also a later one that waits.)
                let is_shown = message.edit_error.is_some() || message.waits.edit;
                let edit = change.edit.as_ref().filter(|_| !is_shown);
                if let Some(edit) = edit.and_then(|edit| edit.content()) {
                    crate::matrix::convert::lay_over(message, edit, own, ignored);
                }
                &mut message.edit_error
            }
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
    let key = sanitize_line(key);
    let Some(there) = reactions.iter_mut().find(|there| there.key == key) else {
        reactions.push(Reaction {
            key,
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

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::message::{ReplacementMetadata, RoomMessageEventContent};
    use matrix_sdk::ruma::{owned_event_id, user_id};
    use matrix_sdk_base::store::SerializableEventContent;

    use super::*;
    use crate::matrix::held_up::UnsentEdit;
    use crate::model::MsgKind;

    fn edited_into(words: &str) -> RefusedChange {
        let event = owned_event_id!("$e:localhost");
        let content = RoomMessageEventContent::text_plain(words);
        let content = content.make_replacement(ReplacementMetadata::new(event.clone(), None));
        let content = SerializableEventContent::new(&content.into()).unwrap();
        RefusedChange {
            event,
            kind: Kind::Edit,
            edit: Some(UnsentEdit::new(content)),
            why: "too large".to_owned(),
        }
    }

    /// The text that was refused is laid over a message only where nothing newer is shown, and never over
    /// one that is deleted. It is marked in every case.
    #[test]
    fn a_refused_edit_covers_neither_a_later_one_nor_a_deletion() {
        type Changes = fn(&mut Message);
        let cases: [(&str, Changes, &str); 4] = [
            ("the timeline does not know", |_| {}, "better"),
            (
                "the timeline shows it",
                |message| message.edit_error = Some("no".to_owned()),
                "hello",
            ),
            (
                "a later one waits",
                |message| message.waits.edit = true,
                "hello",
            ),
            (
                "it is deleted",
                |message| message.kind = MsgKind::Redacted,
                "hello",
            ),
        ];
        for (what, changes, shown) in cases {
            let mut message = Message {
                item: Some(ItemRef::Event("$e:localhost".to_owned())),
                body: "hello".to_owned(),
                own: true,
                ..Message::default()
            };
            changes(&mut message);
            let mut messages = [message];
            let own = user_id!("@me:localhost");
            mark(
                &mut messages,
                &[edited_into("better")],
                own,
                &HashSet::new(),
            );
            assert_eq!(messages[0].body, shown, "{what}");
            assert!(messages[0].edit_error.is_some(), "{what}");
        }
    }
}
