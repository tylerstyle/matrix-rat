//! What notifications ask of one event: whether it is a message at all, whether it belongs to a
//! thread, was deleted, or came with rules that matched, and its text in one line.

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;

use crate::text::sanitize_line;

/// The thread an event belongs to, read from its `m.thread` relation.
pub(super) fn thread_of(event_json: &str) -> Option<String> {
    let event: serde_json::Value = serde_json::from_str(event_json).ok()?;
    let relation = event.get("content")?.get("m.relates_to")?;
    (relation.get("rel_type")?.as_str()? == "m.thread")
        .then(|| relation.get("event_id")?.as_str().map(sanitize_line))
        .flatten()
}

/// Whether the notification rules were applied to an event and one matched. Without that
/// it is unknown whether they were applied at all: an event without rules comes back from
/// the SDK's store with empty ones.
pub(super) fn rules_matched(event: &TimelineEvent) -> bool {
    event
        .push_actions()
        .is_some_and(|actions| !actions.is_empty())
}

/// Whether an event is one that the SDK counts as a message (its `marks_as_unread`): text,
/// a sticker or a poll, or an encrypted one, and no edit.
pub(super) fn is_message(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let kind = raw.get_field::<String>("type").ok().flatten();
    if !matches!(
        kind.as_deref(),
        Some(
            "m.room.message"
                | "m.room.encrypted"
                | "m.sticker"
                | "m.message"
                | "org.matrix.msc1767.message"
                | "m.poll.start"
                | "org.matrix.msc3381.poll.start"
                | "m.poll.end"
                | "org.matrix.msc3381.poll.end"
        )
    ) {
        return false;
    }
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to")?.get("rel_type")?.as_str())
        != Some("m.replace")
}

/// Whether an event is in a thread, as the SDK tells (`m.thread` with its root).
pub(super) fn in_thread(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to"))
        .is_some_and(|relation| {
            relation.get("rel_type").and_then(serde_json::Value::as_str) == Some("m.thread")
                && relation
                    .get("event_id")
                    .is_some_and(serde_json::Value::is_string)
        })
}

/// Whether an event was redacted, as the SDK tells (a `redacted_because` that is not null).
pub(super) fn redacted(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    raw.get_field::<serde_json::Value>("unsigned")
        .ok()
        .flatten()
        .is_some_and(|unsigned| {
            unsigned
                .get("redacted_because")
                .is_some_and(|because| !because.is_null())
        })
}

/// One line saying what happened.
pub(super) fn describe(event: &AnySyncTimelineEvent) -> String {
    let AnySyncTimelineEvent::MessageLike(event) = event else {
        return "New activity".to_owned();
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma AnySyncMessageLikeEvent and MessageType"
    )]
    match event {
        AnySyncMessageLikeEvent::RoomMessage(message) => match message.as_original() {
            Some(message) => match &message.content.msgtype {
                MessageType::Image(_) => "sent a picture".to_owned(),
                MessageType::Video(_) => "sent a video".to_owned(),
                MessageType::Audio(audio) => {
                    if audio.voice.is_some() {
                        "sent a voice message".to_owned()
                    } else {
                        "sent an audio message".to_owned()
                    }
                }
                MessageType::Location(loc) => {
                    format!(
                        "sent a location: {}",
                        crate::matrix::convert::location_label(loc)
                    )
                }
                MessageType::File(file) => format!("sent a file: {}", file.filename()),
                other => crate::matrix::asked::body(other),
            },
            None => "New activity".to_owned(),
        },
        AnySyncMessageLikeEvent::RoomEncrypted(_) => "Encrypted message".to_owned(),
        AnySyncMessageLikeEvent::Sticker(_) => "sent a sticker".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollStart(poll) => match poll.as_original() {
            Some(poll) => format!(
                "started a poll: {}",
                poll.content.poll_start().question.text
            ),
            None => "New activity".to_owned(),
        },
        AnySyncMessageLikeEvent::PollStart(_) => "started a poll".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollResponse(_)
        | AnySyncMessageLikeEvent::PollResponse(_) => "voted in a poll".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollEnd(_) | AnySyncMessageLikeEvent::PollEnd(_) => {
            "ended a poll".to_owned()
        }
        _ => "New activity".to_owned(),
    }
}
