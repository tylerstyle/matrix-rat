//! The messages of a timeline as a client gets them: each once, cleaned and bounded, with what kind
//! it is and whether it can be taken as the word of the user it names.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use matrix_sdk::deserialized_responses::{DeviceLinkProblem, VerificationLevel, VerificationState};
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::{EventId, UserId};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::{MsgLikeKind, TimelineItem, TimelineItemContent};

use super::single;
use super::watching::WATCH_TAIL;
use crate::agent::proto::{self, Msg};
use crate::matrix::convert::Repeats;
use crate::matrix::safety::IgnoredSet;
use crate::model::Shield;

/// How many of a timeline's newest items are looked at for its newest messages. They
/// are among them unless nearly all of the room's last items are something else (who
/// joined, what was set, the days); what a long timeline holds before them is not
/// looked at, so a look costs the same on a watch's first day and after weeks.
pub(super) const SCAN: usize = 10 * WATCH_TAIL;

/// The newest `most` messages among `items`, oldest first, as they are handed out:
/// what people (and programs) said, not who joined or what was set. A message of
/// ours that the server has not confirmed has no id yet and is left out until it has
/// one. Deleted and unreadable messages are told as such. Everything is cleaned for a
/// terminal and bounded; a message whose own id or whose sender's id cannot be
/// handed out as it is, is left out (an id is never cut or changed). Each message is
/// told once, also when the timeline shows it twice (see [`events_once`]; `repeats` is the
/// timeline's).
///
/// Only those are made: a timeline can hold far more (what a read loaded, a long
/// day), and this runs on every change of a watched room.
pub(super) fn messages(
    items: &Vector<Arc<TimelineItem>>,
    own: &UserId,
    ignored: &IgnoredSet,
    most: usize,
    repeats: &mut Repeats,
) -> Vec<Msg> {
    let now = crate::time::Zone::Local.now();
    let mut left_out = 0usize;
    // The newest [`SCAN`] items, oldest first, without walking the rest.
    let mut newest: Vec<&Arc<TimelineItem>> = items.iter().rev().take(SCAN).collect();
    newest.reverse();
    let mut messages: Vec<Msg> = events_once(newest, repeats)
        .into_iter()
        .rev()
        .filter_map(|item| {
            let event = item.as_event()?;
            let event_id = event.event_id()?;
            let kind = kind(event.content())?;
            let (Some(event_id), Some(sender)) = (
                proto::clean_id(event_id.as_str()),
                proto::clean_id(event.sender().as_str()),
            ) else {
                left_out += 1;
                return None;
            };
            let encryption = event.encryption_info();
            let untrusted = strict_doubt(
                kind,
                encryption.map(|info| &info.verification_state),
                encryption.is_some_and(|info| info.forwarder.is_some()),
            );
            let message = crate::matrix::convert::event_message(
                item.unique_id().0.clone(),
                event,
                own,
                ignored,
                &now,
            )?;
            let (reply_to, media, reactions) = single::beside(&message, said(event.content()));
            let words = proto::Words::of(kind, &message.body, &message.sender);
            Some(Msg {
                event_id,
                sender,
                sender_name: words.sender_name,
                timestamp_ms: message.sent_at.unwrap_or_default(),
                kind: kind.to_owned(),
                body: words.body,
                edited: message.edited,
                own: message.own,
                truncated: words.truncated,
                hidden_characters: words.hidden,
                warning: message.shield.map(|shield| warning(shield).to_owned()),
                verified: untrusted.is_none(),
                untrusted: untrusted.map(str::to_owned),
                reply_to,
                media,
                reactions,
            })
        })
        .take(most)
        .collect();
    messages.reverse();
    if left_out > 0 {
        tracing::debug!(
            left_out,
            "agent: messages with an id that cannot be handed out"
        );
    }
    messages
}

/// The events among `items`, each once: where its first copy stands, as its last copy
/// has it, unless that one is still locked and another was decrypted. A safety net, as
/// `collect::without_repeats` and the app's (`convert::EventDedup`): in a timeline that
/// shows a batch of events twice, what happens to them later (an edit, a deletion)
/// reaches only the trailing copy, while a decryption reaches the copy the SDK finds
/// first. Told twice, the stale copy would pass for a message changed back, and the
/// trailing one for a message that is new.
fn events_once<'a>(
    items: impl IntoIterator<Item = &'a Arc<TimelineItem>>,
    repeats: &mut Repeats,
) -> Vec<&'a TimelineItem> {
    let mut events: Vec<&TimelineItem> = Vec::new();
    let mut at: HashMap<&EventId, usize> = HashMap::new();
    let mut copies = 0;
    for item in items {
        let Some(event_id) = item.as_event().and_then(|event| event.event_id()) else {
            continue;
        };
        match at.entry(event_id) {
            Entry::Occupied(first) => {
                copies += 1;
                let kept = &mut events[*first.get()];
                // Decryption goes one way only, and the SDK decrypts whichever copy
                // it finds by position (a late key, keys from a file), often the
                // first: a copy still locked never stands in for one that was
                // decrypted.
                if !locked(item) || locked(kept) {
                    *kept = item;
                }
            }
            Entry::Vacant(first) => {
                first.insert(events.len());
                events.push(item);
            }
        }
    }
    repeats.taken_out("agent", copies);
    events
}

/// Whether `item` is an event that could not be decrypted (yet).
fn locked(item: &TimelineItem) -> bool {
    item.as_event()
        .is_some_and(|event| event.content().is_unable_to_decrypt())
}

/// The strict judgement of who sent a message: why it cannot be taken as written by
/// the user it names, `None` if it can. It can only if it came encrypted, from a
/// device that its owner has cross-signed, of a user whose identity this account has
/// verified, with a key that came from that device itself. This is stricter than the
/// shield the app shows (`convert::shield`, which does not doubt a sender whom nobody
/// verified): it is for those who act on a certain user's word.
///
/// `state`: what the SDK found out when it decrypted the event, `None` for an event
/// that was not encrypted. `forwarded`: its key was passed on by someone else.
pub(super) fn strict_doubt(
    kind: &str,
    state: Option<&VerificationState>,
    forwarded: bool,
) -> Option<&'static str> {
    match kind {
        // Nothing in them that anyone said.
        "undecryptable" => return Some("undecryptable"),
        "redacted" => return Some("redacted"),
        _ => {}
    }
    let Some(state) = state else {
        // A room without encryption, or sent in the clear in one that has it.
        return Some("not_encrypted");
    };
    match state {
        VerificationState::Verified => forwarded.then_some("unconfirmed"),
        VerificationState::Unverified(level) => Some(match level {
            VerificationLevel::UnverifiedIdentity => "unverified_identity",
            VerificationLevel::VerificationViolation => "identity_changed",
            VerificationLevel::UnsignedDevice
            | VerificationLevel::None(DeviceLinkProblem::MissingDevice) => "unverified_device",
            VerificationLevel::None(DeviceLinkProblem::InsecureSource) => "unconfirmed",
            VerificationLevel::MismatchedSender => "sender_mismatch",
        }),
    }
}

/// What kind of message this is; `None` for what is not a message.
fn kind(content: &TimelineItemContent) -> Option<&'static str> {
    let TimelineItemContent::MsgLike(content) = content else {
        return None;
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk_ui MsgLikeKind"
    )]
    let label = match &content.kind {
        MsgLikeKind::Message(message) => message_kind(message.msgtype()),
        MsgLikeKind::Sticker(_) => "sticker",
        MsgLikeKind::Poll(_) => "poll",
        MsgLikeKind::Redacted => "redacted",
        MsgLikeKind::UnableToDecrypt(_) => "undecryptable",
        _ => "other",
    };
    Some(label)
}

/// The same for the content of a message.
pub(super) fn message_kind(content: &MessageType) -> &'static str {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MessageType")]
    match content {
        MessageType::Text(_) => "text",
        MessageType::Notice(_) | MessageType::ServerNotice(_) => "notice",
        MessageType::Emote(_) => "emote",
        MessageType::Image(_) => "image",
        MessageType::File(_) => "file",
        MessageType::Video(_) => "video",
        MessageType::Audio(audio) if audio.voice.is_some() => "voice",
        MessageType::Audio(_) => "audio",
        MessageType::Location(_) => "location",
        _ => "other",
    }
}

/// What a message says, if it is one with text, a picture or a file.
fn said(content: &TimelineItemContent) -> Option<&MessageType> {
    content.as_message().map(|message| message.msgtype())
}

/// The word for a doubt about the sender.
pub(super) fn warning(shield: Shield) -> &'static str {
    match shield {
        Shield::UnverifiedDevice => "unverified_device",
        Shield::IdentityChanged => "identity_changed",
        Shield::SenderMismatch => "sender_mismatch",
        Shield::NotEncrypted => "not_encrypted",
        Shield::Unconfirmed => "unconfirmed",
    }
}

#[cfg(test)]
mod tests;
