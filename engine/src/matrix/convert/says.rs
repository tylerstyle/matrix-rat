//! What an event says, put into a message in words: a text, a sticker, who joined or left, a new
//! room name. The chat has it from the SDK's timeline, the archive and the gallery from the event
//! alone; both come through [`say`].

use std::collections::HashSet;
use std::sync::Arc;

use jiff::ZonedDateTime;
use matrix_sdk::ruma::events::room::create::RoomCreateEventContent;
use matrix_sdk::ruma::events::room::message::{FormattedBody, MessageType};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::events::{
    AnySyncTimelineEvent, Mentions, StateEventContentChange, StateEventType,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedUserId, UserId};
use matrix_sdk_ui::timeline::{
    AnyOtherStateEventContentChange, MembershipChange, Profile, TimelineDetails,
};

use super::deleted::{Deleter, deletion_reason};
use super::media::{
    attach_media, attach_video, audio_meta, format_location, image_fallback, image_info,
    sticker_parts, waveform_bars,
};
use super::polls::{Poll, convert_poll};
use super::{ambiguous, day_label, display_name, local_time, shown_name};
use crate::model::{DeletedBy, Deletion, MediaKind, Message, MsgKind, Reaction, UtdWhy};
use crate::text::{sanitize, sanitize_line};

/// Maximum formatted HTML payload accepted from an incoming message event.
///
/// Larger payloads (or empty strings left after sanitization stops at its limit) fall
/// back to the message's plain `body`.
pub(in crate::matrix) const MAX_MESSAGE_HTML_BYTES: usize = 128 * 1024;

fn bounded_html(formatted: Option<&FormattedBody>) -> Option<String> {
    bounded_html_with_limit(formatted, MAX_MESSAGE_HTML_BYTES)
}

fn bounded_html_with_limit(formatted: Option<&FormattedBody>, max_bytes: usize) -> Option<String> {
    let body = formatted?.body.as_str();
    (!body.is_empty() && body.len() <= max_bytes).then(|| body.to_owned())
}

/// What an event says, as far as a message shows it. The chat has it from an item of the
/// SDK's timeline ([`super::event_message`]); the archive, the gallery and an agent's older
/// messages have it from the event alone, without a timeline (`collect::archive`).
///
/// What only an open chat knows is not in here: whether and how a message of ours was sent
/// and a doubt about the sender (judged by keys as they are now), which
/// [`super::event_message`] puts into the message, and what became of a request to verify,
/// which the open room adds once it is known (`asked::Requests`).
pub(in crate::matrix) enum Says<'a> {
    Message {
        /// After an edit, what the edit says; so are the `mentions`.
        content: &'a MessageType,
        mentions: Option<&'a Mentions>,
        edited: bool,
        /// Its event as it was first sent (see [`attach_video`]).
        sent: Option<&'a Raw<AnySyncTimelineEvent>>,
    },
    Sticker(&'a StickerEventContent),
    Poll(Poll),
    Deleted {
        by: Deleter,
        reason: Option<&'a str>,
    },
    /// It cannot be decrypted.
    Locked(UtdWhy),
    /// A message of a kind that is not known here.
    Unsupported,
    Membership {
        user: &'a UserId,
        /// What the change calls them.
        name: Option<String>,
        change: Option<MembershipChange>,
        /// Whether they are invited after it.
        invites: bool,
    },
    Profile,
    State {
        what: StateEventType,
        /// Whether it is the creation of a room that continues an older one ([`leads_back`]).
        continues: bool,
    },
    Call,
    /// An event that makes no sense here.
    Unreadable,
}

/// A message of `sender` that does not say anything yet: whose it is and when it was sent.
pub(in crate::matrix) fn begun(
    sender: &UserId,
    profile: &TimelineDetails<Profile>,
    at: MilliSecondsSinceUnixEpoch,
    own: bool,
    now: &ZonedDateTime,
) -> Message {
    let when = local_time(at);
    Message {
        time: when
            .as_ref()
            .map(|t| t.strftime("%H:%M").to_string())
            .unwrap_or_default(),
        day: when.as_ref().map(|t| day_label(t, now)).unwrap_or_default(),
        date: when.map(|t| t.date()),
        sent_at: Some(u64::from(at.get())),
        own,
        sender: display_name(profile, sender),
        sender_id: Some(sender.to_string()),
        sender_ambiguous: ambiguous(profile),
        ..Message::default()
    }
}

/// The reaction `key` as it is counted under a message, from those who chose it; `None` if
/// all of them are `ignored`.
pub(in crate::matrix) fn reaction<'a>(
    key: &str,
    senders: impl IntoIterator<Item = &'a OwnedUserId>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Option<Reaction> {
    let mut count = 0u32;
    let mut ours = false;
    for sender in senders {
        ours |= sender == own;
        count += u32::from(!ignored.contains(sender));
    }
    (count > 0).then(|| Reaction {
        key: key.to_owned(),
        count,
        own: ours,
        failed: false,
    })
}

/// Makes `message` an answer to the event `id`. `original`: that event where it is at hand,
/// as its sender, their profile, and what it says if it is a message with words.
pub(in crate::matrix) fn answers(
    message: &mut Message,
    id: &EventId,
    original: Option<(&UserId, &TimelineDetails<Profile>, Option<&MessageType>)>,
    ignored: &HashSet<OwnedUserId>,
) {
    message.reply_event = Some(id.to_string());
    message.reply_to = Some(match original {
        Some((sender, ..)) if ignored.contains(sender) => {
            (String::new(), "message from ignored user".to_owned())
        }
        Some((sender, profile, said)) => {
            message.reply_sender = Some(sender.to_string());
            (
                shown_name(profile, sender),
                said.map_or_else(|| "a message".to_owned(), crate::matrix::asked::body),
            )
        }
        None => (String::new(), "an earlier message".to_owned()),
    });
}

/// Puts what an event of `sender` `says` into `message`, and makes the text of other people
/// in it safe to show. `None` for an event that is not worth a line in a chat view.
pub(in crate::matrix) fn say(
    mut message: Message,
    says: Says<'_>,
    sender: &UserId,
    profile: &TimelineDetails<Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Option<Message> {
    // In a line of its own ("… joined") the name stands alone: told apart there.
    let shown = || shown_name(profile, sender);
    // Whom such a line is about, unless it says somebody else.
    let subject = |message: &Message| Some((message.sender.clone(), sender.to_string()));
    match says {
        Says::Message {
            content,
            mentions,
            edited,
            sent,
        } => {
            message.edited = edited;
            message.mentions = mentions.cloned();
            message.body = message_text(&mut message, content, sent);
        }
        Says::Sticker(content) => {
            let (image, body) = sticker_parts(content);
            message.body = body;
            message.image = Some(image);
        }
        Says::Poll(poll) => convert_poll(&mut message, poll, own, ignored),
        Says::Deleted { by, reason } => {
            // A deleted message has no content to doubt.
            message.shield = None;
            message.kind = MsgKind::Redacted;
            message.body = "Message deleted".to_owned();
            message.deleted = Some(Deletion {
                reason: deletion_reason(reason),
                by: match by {
                    Deleter::Sender => DeletedBy::Sender,
                    Deleter::Us => DeletedBy::Us,
                    // Named by `receipts::Names`, as readers are.
                    Deleter::Other(user) => DeletedBy::Other {
                        user_id: user.to_string(),
                        name: sanitize_line(user.as_str()),
                    },
                },
            });
        }
        Says::Locked(why) => {
            message.kind = MsgKind::Undecryptable;
            message.body = why.text().to_owned();
            message.utd = Some(why);
        }
        Says::Unsupported => message.body = "[unsupported message]".to_owned(),
        Says::Membership {
            user,
            name,
            change,
            invites,
        } => {
            // Whom it is about, told apart from a namesake: one's own joining or
            // leaving as the sender is; someone else by the name the change gives
            // them (with their ID where a namesake is loaded: see `mark_namesakes`).
            let shown = shown();
            let (name, who) = if user == sender {
                (message.sender.clone(), shown.clone())
            } else {
                let name = name
                    .map(|name| sanitize_line(&name))
                    .filter(|name| !crate::text::is_blank(name))
                    .unwrap_or_else(|| sanitize_line(user.localpart()));
                (name.clone(), name)
            };
            message.subject = Some((name, user.to_string()));
            let what = membership_change_text(change, invites, &shown);
            system(&mut message, format!("{who} {what}"));
        }
        Says::Profile => {
            message.subject = subject(&message);
            system(&mut message, format!("{} updated their profile", shown()));
        }
        Says::State { what, continues } => {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "foreign ruma StateEventType"
            )]
            let did = match what {
                StateEventType::RoomName => "changed the room name",
                StateEventType::RoomTopic => "changed the topic",
                StateEventType::RoomAvatar => "changed the room picture",
                StateEventType::RoomEncryption => "changed encryption (now on)",
                StateEventType::RoomCreate if continues => {
                    message.continues = true;
                    "created this room to continue an older one"
                }
                StateEventType::RoomCreate => "created the room",
                // Power levels, join rules and the like: noise in a chat view.
                _ => return None,
            };
            message.subject = subject(&message);
            system(&mut message, format!("{} {did}", shown()));
        }
        Says::Call => {
            message.subject = subject(&message);
            system(&mut message, format!("{} started a call", shown()));
        }
        Says::Unreadable => system(&mut message, "An event this app cannot read".to_owned()),
    }
    // Text from other people goes to the terminal: no control characters.
    message.sender = sanitize_line(&message.sender);
    message.body = sanitize(&message.body);
    if let Some((sender, quoted)) = &mut message.reply_to {
        *sender = sanitize_line(sender);
        *quoted = sanitize_line(quoted);
    }
    for reaction in &mut message.reactions {
        reaction.key = sanitize_line(&reaction.key);
    }
    Some(message)
}

/// Puts what a message with `content` is and carries into `message`; its text. `sent`: see
/// [`attach_video`].
fn message_text(
    message: &mut Message,
    content: &MessageType,
    sent: Option<&Raw<AnySyncTimelineEvent>>,
) -> String {
    match content {
        MessageType::Emote(c) => {
            message.kind = MsgKind::Emote;
            message.html = bounded_html(c.formatted.as_ref());
            c.body.clone()
        }
        MessageType::Text(c) => {
            message.html = bounded_html(c.formatted.as_ref());
            c.body.clone()
        }
        MessageType::Notice(c) => {
            message.kind = MsgKind::Notice;
            message.html = bounded_html(c.formatted.as_ref());
            c.body.clone()
        }
        MessageType::ServerNotice(c) => {
            message.kind = MsgKind::Notice;
            c.body.clone()
        }
        MessageType::Image(c) => {
            let image = image_info(
                c.source.clone(),
                c.filename(),
                c.caption(),
                c.info.as_deref(),
            );
            let text = image_fallback(&image);
            message.image = Some(image);
            text
        }
        MessageType::File(c) => {
            let size = c.info.as_ref().and_then(|info| info.size);
            attach_media(
                message,
                MediaKind::File,
                "📎",
                &c.source,
                c.filename(),
                c.caption(),
                size,
                None,
                None,
            )
        }
        MessageType::Video(c) => attach_video(message, c, sent),
        MessageType::Audio(c) => {
            let (kind, icon) = if c.voice.is_some() {
                (MediaKind::Voice, "🎤")
            } else {
                (MediaKind::Audio, "🔊")
            };
            let meta = audio_meta(c);
            // The bounded length: a sender's absurd one is not shown.
            let duration = meta.duration;
            let waveform = waveform_bars(&meta.waveform);
            let size = c.info.as_ref().and_then(|info| info.size);
            let summary = attach_media(
                message,
                kind,
                icon,
                &c.source,
                c.filename(),
                c.caption(),
                size,
                duration,
                waveform.as_deref(),
            );
            if let Some(file) = &mut message.file {
                file.audio = Some(Arc::new(meta));
            }
            summary
        }
        MessageType::Location(c) => format_location(c),
        MessageType::VerificationRequest(_) => {
            message.kind = MsgKind::Notice;
            crate::matrix::asked::ASKED.to_owned()
        }
        other => other.body().to_owned(),
    }
}

/// Text after the subject for a room membership change event. When `change` is `None`
/// (same previous and new membership) and the new state is `invite`, render it as a
/// repeated invitation instead of a generic membership change.
fn membership_change_text(
    change: Option<MembershipChange>,
    is_invite: bool,
    shown: &str,
) -> String {
    match change {
        Some(MembershipChange::Joined | MembershipChange::InvitationAccepted) => {
            "joined".to_owned()
        }
        Some(MembershipChange::Left) => "left".to_owned(),
        Some(MembershipChange::Invited) => format!("was invited by {shown}"),
        Some(MembershipChange::None) if is_invite => format!("was invited again by {shown}"),
        Some(MembershipChange::InvitationRejected) => "declined the invitation".to_owned(),
        Some(MembershipChange::InvitationRevoked) => "had their invitation withdrawn".to_owned(),
        Some(MembershipChange::Kicked) => format!("was removed by {shown}"),
        Some(MembershipChange::Banned | MembershipChange::KickedAndBanned) => {
            format!("was banned by {shown}")
        }
        Some(MembershipChange::Unbanned) => format!("was unbanned by {shown}"),
        Some(MembershipChange::Knocked) => "asked to join".to_owned(),
        _ => "changed membership".to_owned(),
    }
}

fn system(message: &mut Message, text: String) {
    message.kind = MsgKind::System;
    message.body = text;
}

/// Whether a room's creation says it continues an older room (it was made by an
/// upgrade) whose id is a valid one. The line then leads back there, where the room's
/// own lineage agrees (it alone knows the room's id, and leaves out a room that names
/// itself; see `crate::replaced` and the timeline's layout).
pub(in crate::matrix) fn leads_back(creation: &RoomCreateEventContent) -> bool {
    creation
        .predecessor
        .as_ref()
        .is_some_and(|previous| crate::manage::checked_room_id(previous.room_id.as_str()).is_some())
}

/// [`leads_back`] for what the timeline says was set. Once it is deleted it leads nowhere.
pub(super) fn continues_older(change: &AnyOtherStateEventContentChange) -> bool {
    matches!(
        change,
        AnyOtherStateEventContentChange::RoomCreate(StateEventContentChange::Original {
            content,
            ..
        }) if leads_back(content)
    )
}

#[cfg(test)]
mod tests;
