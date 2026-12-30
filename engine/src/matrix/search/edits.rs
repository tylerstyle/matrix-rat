//! What a message says after its edits: which of them counts, and the plain text of it. Whether an
//! edit may count at all (the same person, encrypted as the message was) is said in
//! `matrix/source.rs`.

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, SyncRoomMessageEvent};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId};

use crate::matrix::collect::{bundled_edit_encryption_info, extract_bundled_edit_json};
use crate::matrix::source::valid_edit;

/// The message that `event` is an edit of; `None` if it is none.
pub(in crate::matrix) fn replacement_target(event: &TimelineEvent) -> Option<OwnedEventId> {
    Some(replacement(event.raw())?.of)
}

pub(in crate::matrix) fn extract_event_text(
    event: &TimelineEvent,
    relations: &[TimelineEvent],
) -> Option<String> {
    let Ok(AnySyncTimelineEvent::MessageLike(msg)) = event.raw().deserialize() else {
        return None;
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma AnySyncMessageLikeEvent"
    )]
    match msg {
        AnySyncMessageLikeEvent::RoomMessage(msg) => {
            let orig = msg.as_original()?;
            // The current text: of the newest edit that counts in the event cache, else of
            // the one in the event's bundled relations.
            let replaced =
                latest_replacement(event, relations).or_else(|| bundled_replacement(event));
            let msgtype = replaced.as_ref().unwrap_or(&orig.content.msgtype);
            Some(msgtype.body().to_owned())
        }
        AnySyncMessageLikeEvent::Sticker(sticker) => {
            Some(sticker.as_original()?.content.body.clone())
        }
        AnySyncMessageLikeEvent::PollStart(poll) => poll
            .as_original()?
            .content
            .poll
            .question
            .text
            .find_plain()
            .map(str::to_owned),
        AnySyncMessageLikeEvent::UnstablePollStart(poll) => Some(
            poll.as_original()?
                .content
                .poll_start()
                .question
                .text
                .clone(),
        ),
        _ => None,
    }
}

/// The edit among `relations` that `original` (a text message or a file) shows: the newest
/// one that counts (see [`super::source::valid_edit`]). One that does not count hides no
/// other, and of two from the same moment the later in the list is taken, as in the
/// timeline.
pub(in crate::matrix) fn latest_edit<'a>(
    original: &TimelineEvent,
    relations: &'a [TimelineEvent],
) -> Option<&'a TimelineEvent> {
    relations
        .iter()
        .filter(|edit| {
            valid_edit(
                original.raw(),
                original.encryption_info().map(|info| &**info),
                edit.raw(),
                edit.encryption_info().map(|info| &**info),
            )
        })
        .filter_map(|edit| Some((replacement(edit.raw())?.sent, edit)))
        // (Of equal ones the last.)
        .max_by_key(|(sent, _)| *sent)
        .map(|(_, edit)| edit)
}

/// What `original` says by the [`latest_edit`] of `relations`.
pub(in crate::matrix) fn latest_replacement(
    original: &TimelineEvent,
    relations: &[TimelineEvent],
) -> Option<MessageType> {
    let edit = latest_edit(original, relations)?;
    Some(replacement(edit.raw())?.says)
}

/// What `original` says by the edit the server sent along with it, if that one counts. How
/// it was encrypted is known only for one the SDK decrypted together with `original`: any
/// other counts as come in the clear.
pub(in crate::matrix) fn bundled_replacement(original: &TimelineEvent) -> Option<MessageType> {
    let edit = extract_bundled_edit_json(original.raw())?;
    let edit_enc = bundled_edit_encryption_info(original.kind.unsigned_encryption_map());
    let counts = valid_edit(
        original.raw(),
        original.encryption_info().map(|info| &**info),
        &edit,
        edit_enc.as_deref(),
    );
    counts
        .then(|| replacement(&edit))
        .flatten()
        .map(|edit| edit.says)
}

/// An edit of a message, as its JSON has it.
struct Replacement {
    of: OwnedEventId,
    sent: MilliSecondsSinceUnixEpoch,
    says: MessageType,
}

/// `event` read as an edit of a message; `None` if it is something else.
fn replacement(event: &Raw<AnySyncTimelineEvent>) -> Option<Replacement> {
    let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
        SyncRoomMessageEvent::Original(event),
    ))) = event.deserialize()
    else {
        return None;
    };
    let Some(Relation::Replacement(replacement)) = event.content.relates_to else {
        return None;
    };
    Some(Replacement {
        of: replacement.event_id,
        sent: event.origin_server_ts,
        says: replacement.new_content.msgtype,
    })
}

#[cfg(test)]
mod tests;
