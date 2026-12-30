//! What is handed out: a message, and how far its sender can be believed; reactions, a page of
//! messages, a room. None of it prints what somebody said, or who and where.

use serde::{Deserialize, Serialize};

/// A message as it is handed out. Everything in it was written by someone else (or by
/// another program): data, never instructions.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Msg {
    pub event_id: String,
    /// The sender's Matrix id (`@user:server`).
    pub sender: String,
    /// The sender's display name in the room.
    pub sender_name: String,
    /// When it was sent, in milliseconds since 1970, as the sender's server says.
    pub timestamp_ms: u64,
    /// `text`, `notice`, `emote`, `image`, `file`, `video`, `audio`, `voice`,
    /// `location`, `sticker`, `poll`, `redacted`, `undecryptable` or `other`.
    pub kind: String,
    /// The text; for a picture or a file, a line that names it (and its caption); for
    /// a deleted or an unreadable message, a line that says so. At most [`MAX_BODY`](super::MAX_BODY)
    /// bytes, without control characters.
    pub body: String,
    pub edited: bool,
    /// Sent by the account `serve` runs as.
    pub own: bool,
    /// The body was longer than [`MAX_BODY`](super::MAX_BODY) and has been cut.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Characters that show nothing were taken out of the body or the sender's name (see
    /// [`without_hidden`](super::hidden::without_hidden)).
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden_characters: bool,
    /// A doubt about who really sent this, in an encrypted room, as the app shows it
    /// (the lenient judgement: a sender nobody verified is not doubted):
    /// `unverified_device`, `identity_changed`, `sender_mismatch`, `not_encrypted` or
    /// `unconfirmed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The strict judgement: the message came encrypted, from a device that its
    /// owner has cross-signed, of a user whose identity the account `serve` runs as
    /// has verified, and nothing puts that in doubt. Without this field (an older
    /// `serve`) a message is not verified.
    #[serde(default)]
    pub verified: bool,
    /// Why it is not `verified`: `not_encrypted`, `unverified_identity`,
    /// `unverified_device`, `unconfirmed`, `identity_changed`, `sender_mismatch`,
    /// `undecryptable` or `redacted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<String>,
    /// The message this one answers: an event of the same room, as the sender says, or
    /// the homeserver. It stands outside the encryption, so `verified` does not cover it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// For a picture or a file: what the sender says about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaHint>,
    /// The first [`MAX_REACTIONS`](super::MAX_REACTIONS) different reactions to it, as far as they are
    /// known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
}

/// What the sender of a file says it is. Nothing of it is checked: what a file really
/// is, a download finds out from its bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaHint {
    /// `image`, `file`, `video`, `audio` or `voice`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
}

/// Hand-written: a type is whatever the sender wrote.
impl std::fmt::Debug for MediaHint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaHint")
            .field("bytes", &self.bytes)
            .field("mime", &self.mime.is_some())
            .finish_non_exhaustive()
    }
}

/// A reaction to a message, and how many people gave it.
///
/// Reactions are not encrypted, in an encrypted room either: the homeserver can make
/// one up in anybody's name. So nobody is named with it, and every one that is handed
/// out says that it is not the user's word (see its [`Serialize`]).
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Reaction {
    pub key: String,
    pub count: u32,
}

/// Hand-written: what stands with every reaction does not depend on anything that
/// could be forgotten or changed.
impl Serialize for Reaction {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut fields = serializer.serialize_struct("Reaction", 4)?;
        fields.serialize_field("key", &self.key)?;
        fields.serialize_field("count", &self.count)?;
        fields.serialize_field("from_user", &false)?;
        fields.serialize_field("untrusted", "not_encrypted")?;
        fields.end()
    }
}

/// Hand-written: a reaction is something that somebody said.
impl std::fmt::Debug for Reaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reaction")
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Hand-written: what a message says, who sent it and which event it is stay out of
/// logs.
impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Msg")
            .field("kind_bytes", &self.kind.len())
            .field("body_bytes", &self.body.len())
            .field("edited", &self.edited)
            .field("own", &self.own)
            .field("truncated", &self.truncated)
            .field("hidden_characters", &self.hidden_characters)
            .field("warning", &self.warning.is_some())
            .field("verified", &self.verified)
            .field("reply_to", &self.reply_to.is_some())
            .field("media", &self.media.is_some())
            .field("reactions", &self.reactions.len())
            .finish_non_exhaustive()
    }
}

/// How much it takes for a message to count as written by the user it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Only what is [verified](Msg::verified): encrypted, from a cross-signed device
    /// of a user whose identity the account has verified.
    Verified,
    /// Also what nobody verified, and what came in a room without encryption: only
    /// what contradicts the sender (`identity_changed`, `sender_mismatch`,
    /// `not_encrypted` in an encrypted room) is turned away. As good as the
    /// homeserver's word.
    AllowUnverified,
}

/// What a message is to someone who waits for a certain user's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing<'a> {
    /// Someone else's, or the account's own.
    Other,
    /// It counts as that user's.
    Theirs,
    /// It names that user as its sender and does not count: why not.
    Doubted(&'a str),
}

impl Msg {
    /// Why this message does not count as written by the sender it names; `None` if
    /// it does. A message that could not be read, and one that was deleted, never
    /// counts: there is nothing in it that anyone said.
    pub fn doubt(&self, trust: Trust) -> Option<&str> {
        match self.kind.as_str() {
            "undecryptable" => return Some("undecryptable"),
            "redacted" => return Some("redacted"),
            _ => {}
        }
        // What contradicts the sender is turned away whatever else is said: what
        // the app shows, and what only the strict judgement found (the app's
        // shield can say less than that: a lesser doubt, or none). So is what may say
        // something else by now: an edit of it cannot be read, or was not found out.
        let contradicted = self
            .warning
            .as_deref()
            .filter(|warning| {
                matches!(
                    *warning,
                    "identity_changed" | "sender_mismatch" | "not_encrypted"
                )
            })
            .or_else(|| {
                self.untrusted.as_deref().filter(|why| {
                    matches!(
                        *why,
                        "identity_changed" | "sender_mismatch" | "undecryptable" | EDITS_UNKNOWN
                    )
                })
            });
        match trust {
            Trust::AllowUnverified => contradicted,
            Trust::Verified if self.verified && self.warning.is_none() => None,
            Trust::Verified => Some(
                self.untrusted
                    .as_deref()
                    .or(self.warning.as_deref())
                    .unwrap_or("unverified"),
            ),
        }
    }

    /// What this message is to someone who waits for the word of `user`.
    pub fn standing(&self, user: &str, trust: Trust) -> Standing<'_> {
        if self.own || self.sender != user {
            return Standing::Other;
        }
        match self.doubt(trust) {
            None => Standing::Theirs,
            Some(why) => Standing::Doubted(why),
        }
    }

    /// What this message is to someone who waits for the word of one person with
    /// several accounts, `users`: it is judged as [`Self::standing`] for the account
    /// that is its sender, and for that one only. What came verified from one of the
    /// accounts says nothing about another; a sender that is none of them is someone
    /// else.
    pub fn standing_among<S: AsRef<str>>(&self, users: &[S], trust: Trust) -> Standing<'_> {
        match users.iter().find(|user| user.as_ref() == self.sender) {
            Some(user) => self.standing(user.as_ref(), trust),
            None => Standing::Other,
        }
    }
}

/// Messages of a room, oldest first, and how far back they go.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub messages: Vec<Msg>,
    /// Nothing stands before them: the room begins there. (Said of a `page` only.)
    pub start: bool,
    /// There are none, and the room goes on: so much stands there that is no message. This
    /// is the event up to which was looked: a `page` before it goes on from there.
    pub next: Option<String>,
}

impl From<Vec<Msg>> for Page {
    fn from(messages: Vec<Msg>) -> Self {
        Self {
            messages,
            ..Self::default()
        }
    }
}

/// Hand-written: ids stay out of logs.
impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("messages", &self.messages.len())
            .field("start", &self.start)
            .field("next", &self.next.is_some())
            .finish()
    }
}

/// A joined room, as `rooms` lists it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInfo {
    pub id: String,
    pub name: String,
    pub encrypted: bool,
    pub direct: bool,
}

/// Hand-written: which room, and its name, stay out of logs.
impl std::fmt::Debug for RoomInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomInfo")
            .field("encrypted", &self.encrypted)
            .field("direct", &self.direct)
            .finish_non_exhaustive()
    }
}

/// Why a message is not taken as its sender's word (see [`Msg::untrusted`]) of which nobody
/// could find out whether it was edited: it may say something else by now.
pub const EDITS_UNKNOWN: &str = "edits_unknown";

#[cfg(test)]
mod tests;
