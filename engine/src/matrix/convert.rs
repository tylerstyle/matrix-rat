//! Turning SDK timeline items into what the UI shows.
//!
//! | File | Holds |
//! |---|---|
//! | `timeline.rs` | the messages of a whole timeline, kept until an item changes |
//! | `repeats.rs` | events that the timeline holds twice |
//! | `says.rs` | what an event says, in words |
//! | `media.rs` | pictures, stickers, sounds, videos, files and places |
//! | `polls.rs` | a poll with its votes |
//! | `deleted.rs` | who deleted a message, and why |
//!
//! Here: one message of one item ([`event_message`]) with what only an open chat knows of it (sent
//! or not, a doubt about its sender), the names of people, days and times, and the line that the
//! room list shows ([`preview`]).

mod deleted;
mod media;
mod polls;
mod repeats;
mod says;
mod timeline;
mod unsent_edit;

use std::collections::HashSet;

use jiff::ZonedDateTime;
use matrix_sdk::ruma::events::StateEventContentChange;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedUserId, UserId};
use matrix_sdk_base::crypto::types::events::UtdCause;
use matrix_sdk_ui::timeline::{
    EventSendState, EventTimelineItem, MsgLikeKind, Profile, TimelineDetails, TimelineEventItemId,
    TimelineItemContent,
};
use says::continues_older;

use crate::model::{ItemRef, Message, MsgKind, SendState, Shield, UtdWhy, disambiguated};
use crate::text::sanitize_line;
use crate::time::Zone;

pub(super) use deleted::{Because, Deleter, deleter, is_gone, redacted_because};
pub(super) use media::location_label;
#[cfg(any(test, feature = "fuzzing"))]
pub(super) use media::{audio_meta, format_location, image_info, sticker_parts};
pub(super) use polls::Poll;
#[cfg(any(test, feature = "fuzzing"))]
pub(super) use polls::convert_poll;
pub(super) use repeats::{EventDedup, Repeats, takes_over};
pub(super) use says::{Says, answers, begun, leads_back, reaction, say};
pub(super) use timeline::Reuse;
#[cfg(test)]
pub use timeline::convert;
#[cfg(test)]
pub(super) use timeline::convert_at;
pub(super) use unsent_edit::{lay_over, lay_poll_over};

/// Why a message could not be decrypted, from the cause the SDK worked out: `None` for one
/// that is not encrypted the way messages in rooms are.
pub(super) fn utd_why(cause: Option<UtdCause>) -> UtdWhy {
    let Some(cause) = cause else {
        return UtdWhy::Unsupported;
    };
    match cause {
        UtdCause::Unknown => UtdWhy::NoKey,
        UtdCause::SentBeforeWeJoined => UtdWhy::SentBeforeJoin,
        UtdCause::VerificationViolation => UtdWhy::SenderIdentityChanged,
        UtdCause::UnsignedDevice => UtdWhy::SenderDeviceUnsigned,
        UtdCause::UnknownDevice => UtdWhy::SenderDeviceUnknown,
        UtdCause::HistoricalMessageAndBackupIsDisabled => UtdWhy::HistoryNoBackup,
        UtdCause::HistoricalMessageAndDeviceIsUnverified => UtdWhy::HistoryNeedsVerification,
        UtdCause::WithheldForUnverifiedOrInsecureDevice => UtdWhy::WithheldUnverified,
        UtdCause::WithheldBySender => UtdWhy::Withheld,
        UtdCause::Malformed => UtdWhy::Malformed,
    }
}

/// Applies the room's current synced own display name to already-loaded own messages so
/// non-ambiguous display name changes do not wait for old SDK timeline items to refresh.
pub(super) fn apply_own_display_name(messages: &mut [Message], own_name: Option<&str>) {
    let Some(name) = own_name else {
        return;
    };
    if crate::text::is_blank(name) {
        return;
    }
    for msg in messages {
        if msg.own && !matches!(msg.kind, MsgKind::System | MsgKind::ReadMarker) {
            msg.sender = name.to_owned();
        }
    }
}

/// One line saying what a message is, for the room list.
pub(super) fn preview(content: &TimelineItemContent) -> String {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk_ui TimelineItemContent, MsgLikeKind, and ruma MessageType"
    )]
    let text = match content {
        TimelineItemContent::MsgLike(content) => match &content.kind {
            MsgLikeKind::Message(message) => match message.msgtype() {
                MessageType::Image(_) => "sent a picture".to_owned(),
                MessageType::Video(_) => "sent a video".to_owned(),
                MessageType::Audio(audio) => {
                    if audio.voice.is_some() {
                        "sent a voice message".to_owned()
                    } else {
                        "sent an audio message".to_owned()
                    }
                }
                MessageType::Location(loc) => format!("📍 {}", location_label(loc)),
                MessageType::File(file) => format!("📎 {}", file.filename()),
                other => super::asked::body(other),
            },
            MsgLikeKind::Sticker(_) => "sent a sticker".to_owned(),
            MsgLikeKind::Poll(poll) => {
                let q = sanitize_line(&poll.results().question);
                let q = q.trim();
                if q.is_empty() {
                    "started a poll".to_owned()
                } else {
                    format!("📊 {q}")
                }
            }
            MsgLikeKind::Redacted => "deleted a message".to_owned(),
            MsgLikeKind::UnableToDecrypt(_) => "encrypted message".to_owned(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    // The first line with something on it, without a quoted reply above it.
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('>'))
        .unwrap_or_default();
    crate::text::truncate(&sanitize_line(line), 160)
}

/// The name of `user`: their display name, or the first part of their ID where they
/// have none (which the SDK counts as their name too, when it looks for others of the
/// same name).
pub(super) fn display_name(profile: &TimelineDetails<Profile>, user: &UserId) -> String {
    if let TimelineDetails::Ready(Profile {
        display_name: Some(name),
        ..
    }) = profile
        && !crate::text::is_blank(&sanitize_line(name))
    {
        sanitize_line(name)
    } else {
        user.localpart().to_owned()
    }
}

/// Whether someone else in the room goes by the same name, as far as the SDK knows (in
/// a room whose members are not all loaded yet it may not know).
pub(super) fn ambiguous(profile: &TimelineDetails<Profile>) -> bool {
    matches!(
        profile,
        TimelineDetails::Ready(Profile {
            display_name_ambiguous: true,
            ..
        })
    )
}

/// The name of `user` as shown: with their ID after it where someone else in the room
/// goes by the same name.
pub(super) fn shown_name(profile: &TimelineDetails<Profile>, user: &UserId) -> String {
    let name = display_name(profile, user);
    if ambiguous(profile) {
        disambiguated(&name, user.as_str())
    } else {
        name
    }
}

pub(super) fn local_time(timestamp: MilliSecondsSinceUnixEpoch) -> Option<ZonedDateTime> {
    Zone::Local.at_millis(u64::from(timestamp.get()))
}

/// "Today", "Yesterday", or a date.
pub fn day_label(when: &ZonedDateTime, now: &ZonedDateTime) -> String {
    crate::dates::day_line(when.date(), now.date())
}

/// The text of a message, a change or a deletion that could not be sent: `reason`, and when the
/// failure may pass, that it is tried again by itself (`outbox` does that).
fn send_error(reason: String, recoverable: bool) -> String {
    match (recoverable, reason.is_empty()) {
        (true, true) => "trying again".to_owned(),
        (true, false) => format!("{reason} · trying again"),
        (false, _) => reason,
    }
}

/// `None` for events that are not worth a line in a chat view.
pub(super) fn event_message(
    id: String,
    event: &EventTimelineItem,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
) -> Option<Message> {
    if !event.is_own() && ignored.contains(event.sender()) {
        return None;
    }
    let mut message = Message {
        shield: shield(event),
        id,
        item: Some(match event.identifier() {
            TimelineEventItemId::EventId(id) => ItemRef::Event(id.to_string()),
            TimelineEventItemId::TransactionId(id) => ItemRef::Transaction(id.to_string()),
        }),
        state: match event.send_state() {
            Some(EventSendState::NotSentYet { .. }) => SendState::Sending,
            Some(EventSendState::SendingFailed { .. }) => SendState::Failed,
            _ => SendState::Sent,
        },
        encrypted: event.encryption_info().is_some() || event.content().is_unable_to_decrypt(),
        ..begun(
            event.sender(),
            event.sender_profile(),
            event.timestamp(),
            event.is_own(),
            now,
        )
    };
    match event.send_state() {
        // The browser learns nothing of an upload's progress (`Uploads::new`): all the
        // SDK says there is that a part is done, as 100%, while the file itself still goes.
        Some(EventSendState::NotSentYet {
            progress: Some(upload),
        }) if cfg!(not(target_family = "wasm")) => {
            let progress = upload.progress;
            message.upload = Some((progress.current as u64, progress.total as u64));
        }
        Some(EventSendState::SendingFailed {
            error,
            is_recoverable,
        }) => {
            message.send_error = Some(send_error(
                super::upload::failure_reason(error),
                *is_recoverable,
            ));
            message.tried_again.message = *is_recoverable;
            message.send_lost = super::upload::file_gone(error);
        }
        _ => {}
    }
    // Our changes to it that could not be sent: they wait for Enter or Del, and hold up
    // what we send after them in the room (see `prepare_messages`).
    if let Some(EventSendState::SendingFailed {
        error,
        is_recoverable,
    }) = event.edit_send_state()
    {
        message.edit_error = Some(send_error(
            super::upload::failure_reason(error),
            *is_recoverable,
        ));
        message.tried_again.changes.edit = *is_recoverable;
    }
    if let Some(EventSendState::SendingFailed {
        error,
        is_recoverable,
    }) = event.redaction_send_state()
    {
        message.delete_error = Some(send_error(
            super::upload::failure_reason(error),
            *is_recoverable,
        ));
        message.tried_again.changes.deletion = *is_recoverable;
    }
    // (Whether they wait for something else, or are gone in a moment, is not known here.)
    let on_its_way = |state| matches!(state, Some(&EventSendState::NotSentYet { .. }));
    message.waits.edit = on_its_way(event.edit_send_state());
    message.waits.deletion = on_its_way(event.redaction_send_state());

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk_ui TimelineItemContent, TimelineDetails and MsgLikeKind"
    )]
    let says = match event.content() {
        TimelineItemContent::MsgLike(content) => {
            message.thread = super::threads::summary(content, ignored);
            // Any event can carry reactions; they are shown under messages only, and those
            // on other events are left out.
            message.reactions = event
                .reactions()
                .iter()
                .filter_map(|(key, senders)| {
                    let mut reaction = reaction(key, senders.keys(), own, ignored)?;
                    let ours = senders.get(own).and_then(|info| info.send_state.as_ref());
                    message.waits.reaction |= on_its_way(ours);
                    if let Some(EventSendState::SendingFailed {
                        error,
                        is_recoverable,
                    }) = ours
                    {
                        reaction.failed = true;
                        message.tried_again.changes.reaction |= *is_recoverable;
                        message.reaction_error.get_or_insert_with(|| {
                            send_error(super::upload::failure_reason(error), *is_recoverable)
                        });
                    }
                    Some(reaction)
                })
                .collect();
            if let Some(reply) = &content.in_reply_to {
                let original = match &reply.event {
                    TimelineDetails::Ready(original) => Some((
                        &*original.sender,
                        &original.sender_profile,
                        original.content.as_message().map(|said| said.msgtype()),
                    )),
                    _ => None,
                };
                answers(&mut message, &reply.event_id, original, ignored);
            }
            match &content.kind {
                MsgLikeKind::Message(said) => Says::Message {
                    content: said.msgtype(),
                    mentions: said.mentions(),
                    edited: said.is_edited(),
                    sent: event.original_json(),
                },
                MsgLikeKind::Redacted => Says::Deleted {
                    by: deleter(event, own),
                    reason: event.redaction_reason(),
                },
                MsgLikeKind::UnableToDecrypt(encrypted) => {
                    Says::Locked(utd_why(encrypted.utd_cause()))
                }
                MsgLikeKind::Sticker(sticker) => Says::Sticker(sticker.content()),
                MsgLikeKind::Poll(poll) => Says::Poll(Poll::of(poll, event.is_editable())),
                _ => Says::Unsupported,
            }
        }
        TimelineItemContent::MembershipChange(change) => Says::Membership {
            user: change.user_id(),
            name: change.display_name(),
            change: change.change(),
            invites: matches!(
                change.content(),
                StateEventContentChange::Original { content, .. }
                    if content.membership == MembershipState::Invite
            ),
        },
        TimelineItemContent::ProfileChange(_) => Says::Profile,
        TimelineItemContent::OtherState(state) => Says::State {
            what: state.content().event_type(),
            continues: continues_older(state.content()),
        },
        TimelineItemContent::CallInvite | TimelineItemContent::RtcNotification { .. } => Says::Call,
        _ => Says::Unreadable,
    };
    say(
        message,
        says,
        event.sender(),
        event.sender_profile(),
        own,
        ignored,
    )
}

/// What the SDK advises to warn about, in its lenient mode: people who have never been
/// verified are not marked (most contacts never are), only what contradicts an
/// expectation. "Authenticity not guaranteed" covers harmless history restored from
/// the backup as well as a device that could not be tied to its owner; the SDK does
/// not tell them apart, so it is shown, as a quiet remark rather than a warning.
fn shield(event: &EventTimelineItem) -> Option<Shield> {
    use matrix_sdk_ui::timeline::TimelineEventShieldState as State;
    use matrix_sdk_ui::timeline::TimelineEventShieldStateCode as Code;
    let (State::Red { code } | State::Grey { code }) = event.get_shield(false) else {
        return None;
    };
    match code {
        Code::UnknownDevice | Code::UnsignedDevice => Some(Shield::UnverifiedDevice),
        Code::VerificationViolation => Some(Shield::IdentityChanged),
        Code::MismatchedSender => Some(Shield::SenderMismatch),
        Code::SentInClear => Some(Shield::NotEncrypted),
        Code::AuthenticityNotGuaranteed => Some(Shield::Unconfirmed),
        // Never produced in lenient mode.
        Code::UnverifiedIdentity => None,
    }
}

#[cfg(test)]
mod tests;
