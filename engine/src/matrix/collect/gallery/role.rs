//! What an event of the room's history is to the walk ([`role()`]): a message that may be an entry
//! of the gallery, an edit, a deletion, something not decrypted yet, or nothing that matters there.

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::OwnedEventId;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, SyncRoomMessageEvent};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;

/// What an event is to the walk.
pub(super) enum Role {
    /// A message that may be an entry: one with a picture, a video or a file, or one
    /// whose edits may have given it one.
    Message {
        id: OwnedEventId,
        media: bool,
    },
    /// A message the server deleted already, encrypted or not: nothing of it is left.
    Deleted {
        id: OwnedEventId,
    },
    /// An edit of message `of`.
    Edit {
        id: OwnedEventId,
        of: OwnedEventId,
    },
    /// The deletion of event `of`.
    Deletion {
        of: OwnedEventId,
    },
    /// Not decrypted (yet).
    Locked,
    Other,
}

pub(super) fn role(event: &TimelineEvent, rules: &RoomVersionRules) -> Role {
    if event.kind.is_utd() {
        return Role::Locked;
    }
    let Ok(parsed) = event.kind.raw().deserialize() else {
        return Role::Other;
    };
    if let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(deletion)) =
        &parsed
    {
        return match deletion.redacts(&rules.redaction) {
            Some(of) => Role::Deletion { of: of.to_owned() },
            None => Role::Other,
        };
    }
    // In an encrypted room, what the server deleted is left as an encrypted event
    // with nothing in it: no ciphertext to decrypt, and no telling what it was.
    if let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(
        SyncMessageLikeEvent::Redacted(deleted),
    )) = &parsed
    {
        return Role::Deleted {
            id: deleted.event_id.clone(),
        };
    }
    let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(message)) = parsed
    else {
        return Role::Other;
    };
    let message = match message {
        SyncRoomMessageEvent::Original(message) => message,
        SyncRoomMessageEvent::Redacted(deleted) => {
            return Role::Deleted {
                id: deleted.event_id,
            };
        }
    };
    let id = message.event_id;
    if let Some(Relation::Replacement(replacement)) = message.content.relates_to {
        return Role::Edit {
            id,
            of: replacement.event_id,
        };
    }
    // Or the edit a server holds among its relations, which may make a text a file:
    // checked with the others when the messages are made.
    let bundled = message
        .unsigned
        .relations
        .replace
        .as_deref()
        .and_then(|edit| {
            let Some(Relation::Replacement(replacement)) = &edit.content.relates_to else {
                return None;
            };
            Some(&replacement.new_content.msgtype)
        });
    let media = is_media(&message.content.msgtype) || bundled.is_some_and(is_media);
    Role::Message { id, media }
}

/// Whether a message of this type may be an entry: a picture, a video, a file or
/// a sound file. A voice message is talk, not something shared.
fn is_media(msgtype: &MessageType) -> bool {
    matches!(
        msgtype,
        MessageType::Image(_) | MessageType::Video(_) | MessageType::File(_)
    ) || matches!(msgtype, MessageType::Audio(audio) if audio.voice.is_none())
}

#[cfg(test)]
mod tests;
