//! The protocol of the agent socket: one JSON object per line, each way.
//!
//! A client sends a request line and reads the answer. Every answer starts with a
//! header line, `{"ok":true,…}` or `{"ok":false,"error":"<code>","message":"…"}`:
//!
//! | Request | Answer |
//! |---|---|
//! | `{"op":"rooms"}` | `{"ok":true,"count":N}`, then N lines `{"room":{id,name,encrypted,direct}}` |
//! | `{"op":"send","room":R,"text":T}` | `{"ok":true,"event_id":"$…"}` |
//! | `{"op":"read","room":R,"limit":N}` | `{"ok":true,"room":"!…","count":N}`, then N lines `{"message":{…}}`, oldest first |
//! | `{"op":"listen","room":R}` | `{"ok":true,"room":"!…"}`, then a line `{"message":{…}}` for every message that is new, and `{"message":{…},"changed":true}` for one that was there before and has changed, until the client goes away; an `{"ok":false,…}` line if the stream has to end |
//! | `{"op":"reply","room":R,"event_id":E,"text":T}` | `{"ok":true,"event_id":"$…"}`: like `send`, as an answer to the message `E` |
//! | `{"op":"page","room":R,"before":E,"limit":N}` | as `read`: the messages before `E` |
//! | `{"op":"edit","room":R,"event_id":E,"signature":S,"text":T}` | `{"ok":true,"room":"!…","event_id":E}`: the account's own message `E`, which begins with `S`, says `T` now, which begins with `S` too |
//! | `{"op":"react","room":R,"event_id":E,"key":K}` | `{"ok":true,"room":"!…","event_id":E,"already":B}`: `B` says that the account's reaction `K` was there before |
//! | `{"op":"download","room":R,"event_id":E}` | `{"ok":true,"room":"!…","message":{…},"name":"…"}`, then see below |
//! | `{"op":"upload","room":R,"name":F,"bytes":N}`, and what there is of `"signature":S`, `"caption":C`, `"reply_to":E` | `{"ok":true,"room":"!…","wants":N}`, then see below |
//! | `send_once`, `reply_once`, `edit_once`, `upload_once`: the parts of the `op` without `_once`, and `"key":K` | that of the `op` without `_once` |
//!
//! `R` is a room id, or the exact name or the main address of a joined room. Several
//! requests may follow each other on one connection, except after `listen`.
//!
//! A `download` is a conversation. `serve` says first which message it is, judged
//! anew, and has fetched nothing yet. The client judges that message; if it wants the
//! file, it sends `{"op":"fetch"}` as the next line, and if not, it goes away. Then
//! come `{"ok":true,"bytes":N,"mime":"…"}` and exactly `N` raw bytes, and after them
//! lines again. Anything the client sends while the bytes are fetched or sent ends the
//! connection. `serve` never opens a path for a client: the bytes go through the
//! socket, and only the client knows where they are kept.
//!
//! An `upload` is one as well. The client says what it has: a file that is called `F`
//! and has `N` bytes. `serve` checks all that was said, waits until it has room for the
//! file, and says that it wants it. Then come exactly `N` raw bytes from the client, and
//! when the server has the file and its message, `{"ok":true,"event_id":"$…"}`. A byte
//! that comes before it is wanted, one that is missing for too long, and one too many
//! end the connection, and nothing is sent; so does a refusal before the bytes are there.
//! With `S` the file is an agent's: its caption `C` begins with `S`, and without a caption
//! it gets one that says `S` and its name. `serve` gets a name and never a path.
//!
//! The four with `_once` are for a client that may have to ask again, because no answer
//! came or one that leaves open whether the message was sent. `K` is a word that the client
//! chose (see [`RetryKey`]): asked for again with the same one, the message is in the room
//! once, and the answer is that of the first try. The key counts for this account's session
//! and one room. A file is asked for and taken again.
//!
//! What came after the first four requests has an `op` of its own, also where a part
//! more in an old one would have done: an older `serve` leaves out the parts it does
//! not know, so a reply would go out as a plain message, a page would be the newest
//! messages, and what was to be there once would be there twice. An `op` it does not know
//! it refuses (see [`UNKNOWN_OP`]).
//!
//! Lines are bounded both ways, and every part of a message is bounded and cleaned
//! where it is made (see [`Msg`]).

use std::borrow::Cow;
use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::message::sanitize::remove_plain_reply_fallback;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

use super::retry::RetryKey;

/// The longest line a client may send.
pub const MAX_REQUEST_LINE: usize = 64 * 1024;
/// The longest line `serve` sends: one message, with a body of [`MAX_BODY`] bytes in
/// which every byte may need escaping, and room for the rest.
pub const MAX_REPLY_LINE: usize = 256 * 1024;
/// The longest text of a `send`.
pub const MAX_TEXT: usize = 16 * 1024;
/// The longest body of a message handed out; what is cut is marked `truncated`.
pub const MAX_BODY: usize = 32 * 1024;
/// The most messages a `read` hands out.
pub const READ_MAX: usize = 100;
/// The messages a `read` hands out when it does not say how many.
pub const READ_DEFAULT: usize = 20;
/// The longest name or id of a room in a request.
pub const MAX_ROOM: usize = 512;
/// The most rooms a `rooms` lists.
pub const MAX_ROOMS: usize = 2000;
/// The longest name (of a room or a sender) handed out, in characters.
pub const MAX_NAME: usize = 256;
/// The longest id (of a room, an event or a user) handed out, in bytes: what Matrix
/// allows. A longer one is not cut, it is not handed out at all.
pub const MAX_ID: usize = 255;
/// The longest reason of a refusal, in characters.
pub const MAX_REASON: usize = 300;
/// The largest file a `download` hands over (as the message states it, and as it
/// comes in), and the largest one an `upload` takes.
pub const MAX_FILE: usize = 25 * 1024 * 1024;
/// The longest type of a file handed out (`image/png`), in bytes.
pub const MAX_MIME: usize = 100;
/// The most different reactions told of a message, and the longest one, in
/// characters.
pub const MAX_REACTIONS: usize = 10;
pub const MAX_KEY: usize = 24;
/// The longest word a reaction may be, in characters.
const MAX_KEY_WORD: usize = 20;
/// The longest name of an agent, in characters.
pub const MAX_AGENT_NAME: usize = 40;
/// How a refusal of an `op` that is not known begins. `serve` has said it like this
/// since its first version, and that is how a client tells that the `serve` it talks
/// to is older than what it asks for.
pub const UNKNOWN_OP: &str = "unknown \"op\"";
/// The longest name of a file in an `upload`, in bytes. What is kept of it is less.
const MAX_FILE_NAME: usize = 1024;
/// What a client sends to have the file of the message it was told.
const FETCH: &str = "fetch";
/// What the `op` of a request that names a [`RetryKey`] ends with.
const ONCE: &str = "_once";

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
    /// a deleted or an unreadable message, a line that says so. At most [`MAX_BODY`]
    /// bytes, without control characters.
    pub body: String,
    pub edited: bool,
    /// Sent by the account `serve` runs as.
    pub own: bool,
    /// The body was longer than [`MAX_BODY`] and has been cut.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Characters that show nothing were taken out of the body or the sender's name (see
    /// [`without_hidden`]).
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
    /// The first [`MAX_REACTIONS`] different reactions to it, as far as they are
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

/// Why a request was not carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// Not a request this protocol knows, or one with a part missing or out of range.
    BadRequest,
    /// The line was longer than [`MAX_REQUEST_LINE`]; the connection is closed.
    TooLong,
    /// No joined room has that id, name or address.
    NotFound,
    /// Several joined rooms have that name.
    Ambiguous,
    /// Too many connections, listeners or requests at once.
    Busy,
    /// The account's rooms, or the first answer of the server, have not arrived yet.
    NotReady,
    /// The Matrix side could not do it; the message says why.
    Failed,
    /// No answer in time (or a line that was begun and not finished).
    Timeout,
    /// A listener that did not read fast enough was dropped.
    TooSlow,
    /// `serve` is stopping, or its session has ended.
    Stopping,
}

impl Code {
    pub const ALL: [Code; 10] = [
        Code::BadRequest,
        Code::TooLong,
        Code::NotFound,
        Code::Ambiguous,
        Code::Busy,
        Code::NotReady,
        Code::Failed,
        Code::Timeout,
        Code::TooSlow,
        Code::Stopping,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::TooLong => "too_long",
            Self::NotFound => "not_found",
            Self::Ambiguous => "ambiguous",
            Self::Busy => "busy",
            Self::NotReady => "not_ready",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::TooSlow => "too_slow",
            Self::Stopping => "stopping",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == text)
    }
}

/// A request that was not carried out: a code for programs, a sentence for people.
#[derive(Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
}

/// Hand-written: the message of a failure can be the SDK's or a server's own text,
/// which names rooms and people.
impl std::fmt::Debug for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Refusal({})", self.code.as_str())
    }
}

impl Refusal {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, message)
    }

    /// The Matrix side said no: `reason` is its text, cleaned and cut.
    pub fn failed(reason: &str) -> Self {
        Self::new(Code::Failed, clean_line(reason, MAX_REASON))
    }

    pub fn stopping() -> Self {
        Self::new(Code::Stopping, "matrix-rat serve is stopping")
    }

    pub fn line(&self) -> String {
        json!({ "ok": false, "error": self.code.as_str(), "message": self.message }).to_string()
    }
}

/// What a client may ask for. A `key`: the client may ask for the same again, and the
/// message is to be there once.
#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    Rooms,
    Send {
        room: String,
        text: String,
        key: Option<RetryKey>,
    },
    Read {
        room: String,
        limit: usize,
    },
    Listen {
        room: String,
    },
    /// Send a text as an answer to a message of the room.
    Reply {
        room: String,
        event_id: String,
        text: String,
        key: Option<RetryKey>,
    },
    /// The messages before one of the room's.
    Page {
        room: String,
        before: String,
        limit: usize,
    },
    /// Change what a message of the account's own says. It must begin with
    /// `signature` (see [`signature`]), and so must the new text.
    Edit {
        room: String,
        event_id: String,
        signature: String,
        text: String,
        key: Option<RetryKey>,
    },
    /// Add a reaction to a message of the room.
    React {
        room: String,
        event_id: String,
        key: String,
    },
    /// Tell of a message with a file, and hand the file over when the client says
    /// that it wants it.
    Download {
        room: String,
        event_id: String,
    },
    /// Send a file, whose bytes follow when `serve` says that it wants them.
    Upload(Upload),
}

/// What an `upload` says of its file, all of it checked.
#[derive(Clone, PartialEq, Eq)]
pub struct Upload {
    pub room: String,
    /// A name without a path (see [`file_name`]).
    pub name: String,
    /// How many bytes follow: 1 to [`MAX_FILE`].
    pub bytes: usize,
    /// The signature of the agent whose file it is (see [`signature`]). `None`: nobody
    /// signs, as with a `send`.
    pub signature: Option<String>,
    /// With a signature it begins with that.
    pub caption: Option<String>,
    /// The message of the room that the file answers.
    pub reply_to: Option<String>,
    /// The client may send the same file again, and it is to be there once.
    pub key: Option<RetryKey>,
}

/// Hand-written: which room, what the file is called and what is said with it stay out
/// of logs.
impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Upload({} bytes)", self.bytes)
    }
}

/// Hand-written: which room, and the text, stay out of logs.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rooms => f.write_str("Rooms"),
            Self::Send { text, .. } => write!(f, "Send({} bytes)", text.len()),
            Self::Read { limit, .. } => write!(f, "Read(limit {limit})"),
            Self::Listen { .. } => f.write_str("Listen"),
            Self::Reply { text, .. } => write!(f, "Reply({} bytes)", text.len()),
            Self::Page { limit, .. } => write!(f, "Page(limit {limit})"),
            Self::Edit { text, .. } => write!(f, "Edit({} bytes)", text.len()),
            Self::React { .. } => f.write_str("React"),
            Self::Download { .. } => f.write_str("Download"),
            Self::Upload(upload) => write!(f, "{upload:?}"),
        }
    }
}

impl Request {
    /// Reads a request line. Parts it does not know are ignored; parts it needs are
    /// checked for their kind and their size.
    pub fn parse(line: &str) -> Result<Self, Refusal> {
        let value: Value =
            serde_json::from_str(line).map_err(|_| Refusal::bad("the line is not JSON"))?;
        let Some(object) = value.as_object() else {
            return Err(Refusal::bad("the line is not a JSON object"));
        };
        let text = |name: &str| -> Result<String, Refusal> {
            match object.get(name) {
                Some(Value::String(text)) => Ok(text.clone()),
                Some(_) => Err(Refusal::bad(format!("\"{name}\" must be a string"))),
                None => Err(Refusal::bad(format!("\"{name}\" is missing"))),
            }
        };
        let room = || -> Result<String, Refusal> {
            let room = text("room")?;
            check_room(&room)?;
            Ok(room)
        };
        let limit = || -> Result<usize, Refusal> {
            match object.get("limit") {
                None | Some(Value::Null) => Ok(READ_DEFAULT),
                Some(limit) => match limit.as_u64() {
                    Some(limit) if (1..=READ_MAX as u64).contains(&limit) => Ok(limit as usize),
                    _ => Err(Refusal::bad(format!(
                        "\"limit\" must be a number from 1 to {READ_MAX}"
                    ))),
                },
            }
        };
        let event = |name: &str| -> Result<String, Refusal> {
            let id = text(name)?;
            check_event(name, &id)?;
            Ok(id)
        };
        let optional = |name: &str| -> Result<Option<String>, Refusal> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(_) => text(name).map(Some),
            }
        };
        let op = text("op")?;
        // `send_once` is a `send` that has to have a key, and so are its like. In an old
        // `op` a key is a part like any other that is not known.
        let (op, once) = match op.strip_suffix(ONCE) {
            Some(op @ ("send" | "reply" | "edit" | "upload")) => {
                (op, Some(RetryKey::parse("key", &text("key")?)?))
            }
            Some(_) | None => (op.as_str(), None),
        };
        match op {
            "rooms" => Ok(Self::Rooms),
            "send" => {
                let room = room()?;
                let text = text("text")?;
                check_text(&text)?;
                Ok(Self::Send {
                    room,
                    text,
                    key: once,
                })
            }
            "read" => {
                let limit = limit()?;
                Ok(Self::Read {
                    room: room()?,
                    limit,
                })
            }
            "listen" => Ok(Self::Listen { room: room()? }),
            "reply" => {
                let (room, event_id) = (room()?, event("event_id")?);
                let text = text("text")?;
                check_text(&text)?;
                Ok(Self::Reply {
                    room,
                    event_id,
                    text,
                    key: once,
                })
            }
            "page" => Ok(Self::Page {
                room: room()?,
                before: event("before")?,
                limit: limit()?,
            }),
            "edit" => {
                let (room, event_id) = (room()?, event("event_id")?);
                let (signature, text) = (text("signature")?, text("text")?);
                check_signed(&signature, &text)?;
                Ok(Self::Edit {
                    room,
                    event_id,
                    signature,
                    text,
                    key: once,
                })
            }
            "react" => {
                let (room, event_id) = (room()?, event("event_id")?);
                let key = text("key")?;
                check_key(&key)?;
                Ok(Self::React {
                    room,
                    event_id,
                    key,
                })
            }
            "download" => Ok(Self::Download {
                room: room()?,
                event_id: event("event_id")?,
            }),
            "upload" => {
                let (room, name) = (room()?, text("name")?);
                if name.len() > MAX_FILE_NAME {
                    return Err(Refusal::bad(format!(
                        "\"name\" is longer than {MAX_FILE_NAME} bytes"
                    )));
                }
                let bytes = object
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .and_then(|bytes| usize::try_from(bytes).ok())
                    .filter(|bytes| (1..=MAX_FILE).contains(bytes))
                    .ok_or_else(|| {
                        Refusal::bad(format!("\"bytes\" must be a number from 1 to {MAX_FILE}"))
                    })?;
                let (signature, caption) = (optional("signature")?, optional("caption")?);
                check_caption(signature.as_deref(), caption.as_deref())?;
                let reply_to = optional("reply_to")?;
                if let Some(id) = &reply_to {
                    check_event("reply_to", id)?;
                }
                Ok(Self::Upload(Upload {
                    room,
                    name: file_name(&name),
                    bytes,
                    signature,
                    caption,
                    reply_to,
                    key: once,
                }))
            }
            _ => Err(Refusal::bad(format!(
                "{UNKNOWN_OP}: use rooms, send, read, listen, reply, page, edit, react, \
                 download, upload, send_once, reply_once, edit_once or upload_once"
            ))),
        }
    }

    /// Whether it names a [`RetryKey`].
    pub fn has_key(&self) -> bool {
        match self {
            Self::Send { key, .. } | Self::Reply { key, .. } | Self::Edit { key, .. } => {
                key.is_some()
            }
            Self::Upload(upload) => upload.key.is_some(),
            Self::Rooms
            | Self::Read { .. }
            | Self::Listen { .. }
            | Self::Page { .. }
            | Self::React { .. }
            | Self::Download { .. } => false,
        }
    }

    pub fn line(&self) -> String {
        match self {
            Self::Rooms => json!({ "op": "rooms" }),
            Self::Send { room, text, key } => {
                once(json!({ "op": "send", "room": room, "text": text }), key)
            }
            Self::Read { room, limit } => json!({ "op": "read", "room": room, "limit": limit }),
            Self::Listen { room } => json!({ "op": "listen", "room": room }),
            Self::Reply {
                room,
                event_id,
                text,
                key,
            } => once(
                json!({ "op": "reply", "room": room, "event_id": event_id, "text": text }),
                key,
            ),
            Self::Page {
                room,
                before,
                limit,
            } => json!({ "op": "page", "room": room, "before": before, "limit": limit }),
            Self::Edit {
                room,
                event_id,
                signature,
                text,
                key,
            } => once(
                json!({
                    "op": "edit",
                    "room": room,
                    "event_id": event_id,
                    "signature": signature,
                    "text": text,
                }),
                key,
            ),
            Self::React {
                room,
                event_id,
                key,
            } => json!({ "op": "react", "room": room, "event_id": event_id, "key": key }),
            Self::Download { room, event_id } => {
                json!({ "op": "download", "room": room, "event_id": event_id })
            }
            Self::Upload(upload) => {
                let mut line = json!({
                    "op": "upload",
                    "room": upload.room,
                    "name": upload.name,
                    "bytes": upload.bytes,
                });
                for (name, value) in [
                    ("signature", &upload.signature),
                    ("caption", &upload.caption),
                    ("reply_to", &upload.reply_to),
                ] {
                    if let Some(value) = value {
                        line[name] = value.as_str().into();
                    }
                }
                once(line, &upload.key)
            }
        }
        .to_string()
    }
}

/// `request` as one that may be repeated, if it has a `key`.
fn once(mut request: Value, key: &Option<RetryKey>) -> Value {
    if let Some(key) = key {
        let op = request["op"].as_str().unwrap_or_default();
        request["op"] = format!("{op}{ONCE}").into();
        request["key"] = key.as_str().into();
    }
    request
}

/// The line with which a client asks for the file of the message it was told.
pub fn fetch_line() -> String {
    json!({ "op": FETCH }).to_string()
}

/// Whether `line` is that one.
pub fn is_fetch(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .is_ok_and(|value| value.get("op").and_then(Value::as_str) == Some(FETCH))
}

/// A room is named by something short that is not blank.
pub fn check_room(room: &str) -> Result<(), Refusal> {
    if room.trim().is_empty() {
        return Err(Refusal::bad("\"room\" is empty"));
    }
    if room.len() > MAX_ROOM {
        return Err(Refusal::bad(format!(
            "\"room\" is longer than {MAX_ROOM} bytes"
        )));
    }
    Ok(())
}

/// A text to send says something and is not longer than [`MAX_TEXT`].
pub fn check_text(text: &str) -> Result<(), Refusal> {
    check_words("text", text)
}

/// The same for the part `name` of a request.
fn check_words(name: &str, text: &str) -> Result<(), Refusal> {
    if text.len() > MAX_TEXT {
        return Err(Refusal::bad(format!(
            "\"{name}\" is longer than {MAX_TEXT} bytes"
        )));
    }
    if crate::text::is_blank(&clean_outgoing(text)) {
        return Err(Refusal::bad(format!("\"{name}\" is empty")));
    }
    Ok(())
}

/// The id of an event, in the part `name` of a request: one that could be handed out,
/// and that begins as every event's does.
pub fn check_event(name: &str, id: &str) -> Result<(), Refusal> {
    if id.starts_with('$') && id.len() > 1 && clean_id(id).is_some() {
        return Ok(());
    }
    Err(Refusal::bad(format!("\"{name}\" is not an event id")))
}

/// What an agent's messages begin with. All agents write from one account, so this is
/// what tells whose a message is.
pub fn signature(name: &str) -> String {
    format!("[{name}] ")
}

/// What a name must not hold: what could end the signature or a line, what a reader
/// or a program could take for the end of a quoted name, and what cannot be seen (two
/// names must not look the same and differ).
fn not_for_a_name(c: char) -> bool {
    let mut one = [0; 4];
    matches!(c, '[' | ']' | '\n' | '"' | '`' | '\\' | '\u{e0000}'..='\u{e007f}')
        || crate::text::unsafe_char(c)
        // A plain space between words is the one blank a name may hold.
        || (c != ' ' && crate::text::is_blank(c.encode_utf8(&mut one)))
}

/// Whether an agent may sign with `name`.
pub fn is_agent_name(name: &str) -> bool {
    name.trim() == name
        && !name.is_empty()
        && !crate::text::is_blank(name)
        && name.chars().count() <= MAX_AGENT_NAME
        && !name.chars().any(not_for_a_name)
}

/// An `edit` names a whole signature, so that it cannot ask for less than an agent's
/// own messages, and its text begins with that signature and says something after it.
pub fn check_signed(signature: &str, text: &str) -> Result<(), Refusal> {
    check_signed_words(signature, "text", text)
}

/// The same for the part `name` of a request.
fn check_signed_words(signature: &str, name: &str, text: &str) -> Result<(), Refusal> {
    check_signature(signature)?;
    check_words(name, text)?;
    match clean_outgoing(text).strip_prefix(signature) {
        None => Err(Refusal::bad(format!(
            "\"{name}\" does not begin with the signature"
        ))),
        Some(said) if crate::text::is_blank(said) => {
            Err(Refusal::bad(format!("\"{name}\" is empty")))
        }
        Some(_) => Ok(()),
    }
}

fn check_signature(signature: &str) -> Result<(), Refusal> {
    let whole = signature
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix("] "))
        .is_some_and(is_agent_name);
    if whole {
        Ok(())
    } else {
        Err(Refusal::bad(
            "\"signature\" must be an agent's name in brackets and a space",
        ))
    }
}

/// What is said with a file: nothing (what an agent sends gets its signature and the
/// file's name then), or a text, which begins with the signature if there is one.
pub fn check_caption(signature: Option<&str>, caption: Option<&str>) -> Result<(), Refusal> {
    match (signature, caption) {
        (Some(signature), Some(caption)) => check_signed_words(signature, "caption", caption),
        (Some(signature), None) => check_signature(signature),
        (None, Some(caption)) => check_words("caption", caption),
        (None, None) => Ok(()),
    }
}

/// What may be a reaction: one emoji (or one other character), or one short word.
/// A reaction is text that goes out unencrypted and that people see beside a message,
/// so there is no room in it for more than that: no blanks, no address.
pub fn check_key(key: &str) -> Result<(), Refusal> {
    use unicode_segmentation::UnicodeSegmentation;
    // Those with joiners and marks in them too: the list knows each as a whole.
    if emojis::get(key).is_some() {
        return Ok(());
    }
    let length = key.chars().count();
    let seen = !crate::text::is_blank(key)
        && !key.chars().any(|c| {
            c.is_whitespace()
                || crate::text::unsafe_char(c)
                || matches!(c, '\u{200b}'..='\u{200d}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
        });
    let one = length <= 8 && key.graphemes(true).nth(1).is_none();
    let word = length <= MAX_KEY_WORD
        && key.contains(char::is_alphanumeric)
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '+' | '-' | '_' | '!' | '?' | '\''));
    if seen && (one || word) {
        return Ok(());
    }
    Err(Refusal::bad(format!(
        "\"key\" must be one emoji or one word of at most {MAX_KEY_WORD} characters"
    )))
}

/// The type a sender states for a file, if it looks like one: `None` for anything
/// that is more, or less, than a type.
pub fn clean_mime(mime: &str) -> Option<String> {
    let part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&c))
    };
    let (kind, subtype) = mime.split_once('/')?;
    (mime.len() <= MAX_MIME && part(kind) && part(subtype)).then(|| mime.to_ascii_lowercase())
}

/// What a sender calls a file, as data to be shown: a name on one line without a path,
/// bounded; `None` if it shows nothing. No file is ever named by it.
pub fn clean_file_name(name: &str) -> Option<String> {
    // Its end counts, where the ending is; an event can hold 64 KiB of the rest.
    let from = name
        .char_indices()
        .rev()
        .nth(MAX_NAME)
        .map_or(0, |(at, _)| at);
    let (name, _) = without_hidden(name.get(from..).unwrap_or_default());
    (!crate::text::is_blank(&name)).then(|| crate::files::safe_name(&name))
}

/// What a file that is sent is called: as [`clean_file_name`], with a word for a name
/// that shows nothing.
pub fn file_name(name: &str) -> String {
    clean_file_name(name).unwrap_or_else(|| "attachment".to_owned())
}

/// The reactions to a message as they are handed out, of `all` with how many people
/// gave each: the first [`MAX_REACTIONS`], cleaned and cut. Those that are the same
/// after that are one, and one that shows nothing is left out.
pub fn reactions<'a>(all: impl IntoIterator<Item = (&'a str, u32)>) -> Vec<Reaction> {
    let mut kept: Vec<Reaction> = Vec::new();
    for (key, count) in all {
        // A key can be as long as an event: what could not be shown is not cleaned.
        let end = key
            .char_indices()
            .nth(8 * MAX_KEY)
            .map_or(key.len(), |(at, _)| at);
        let (key, _) = without_hidden(key.get(..end).unwrap_or_default());
        let key = clean_line(&key, MAX_KEY);
        if count == 0 || crate::text::is_blank(&key) {
            continue;
        }
        if let Some(same) = kept.iter_mut().find(|known| known.key == key) {
            same.count = same.count.saturating_add(count);
        } else if kept.len() < MAX_REACTIONS {
            kept.push(Reaction { key, count });
        }
    }
    kept
}

/// A text on its way out to Matrix: without control characters and the invisible
/// direction overrides. Newlines and tabs stay (code keeps its shape).
pub fn clean_outgoing(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !crate::text::unsafe_char(*c))
        .collect()
}

/// An id (of a room, an event or a user) as it may be handed out: exactly as it is.
/// `None` for one that is empty, longer than [`MAX_ID`], or that holds what a
/// terminal must not get: an id is compared and parsed by whoever receives it, so one
/// that would have to be changed is not handed out at all.
pub fn clean_id(id: &str) -> Option<String> {
    let fine = !id.is_empty()
        && id.len() <= MAX_ID
        && !id.contains(|c: char| c.is_whitespace() || crate::text::unsafe_char(c));
    fine.then(|| id.to_owned())
}

/// Why the worker does nothing with a message: the server knows none by that id, or says
/// that it is not the account's to see. `mcp` tells it from other failures by this text.
pub const NO_SUCH_MESSAGE: &str = "there is no such message in this room";

/// Why a message is not taken as its sender's word (see [`Msg::untrusted`]) of which nobody
/// could find out whether it was edited: it may say something else by now.
pub const EDITS_UNKNOWN: &str = "edits_unknown";

/// One line of text from outside, safe for a terminal and at most `max` characters;
/// what is cut ends with `…`. For names and reasons, which are shown, never for ids.
pub fn clean_line(text: &str, max: usize) -> String {
    let clean = crate::text::sanitize_line(text);
    match clean.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &clean[..at]),
        None => clean,
    }
}

/// What a message says and what its sender is called, as they are handed out.
pub struct Words {
    pub body: String,
    pub sender_name: String,
    /// See [`Msg::truncated`].
    pub truncated: bool,
    /// See [`Msg::hidden_characters`].
    pub hidden: bool,
}

impl Words {
    /// Of a message of the kind `kind` (see [`Msg::kind`]), whose `body` and sender's name
    /// are safe for a terminal already.
    pub fn of(kind: &str, body: &str, sender_name: &str) -> Self {
        let (body, hidden) = without_hidden(body);
        let body = match kind {
            "text" | "notice" | "emote" => Cow::Borrowed(without_quoted(&body)),
            _ => body,
        };
        let (sender_name, in_name) = without_hidden(sender_name);
        let (body, truncated) = bounded_body(body.into_owned());
        Self {
            body,
            sender_name: clean_line(&sender_name, MAX_NAME),
            truncated,
            hidden: hidden || in_name,
        }
    }
}

/// `body` without the lines at its start that some clients put before an answer: who is
/// answered, in angle brackets, and what they said.
///
/// Whether the message says that it is an answer does not count. That stands outside the
/// encryption, and the SDK goes by it (it takes the lines out if it does): the words of a
/// message are the same here either way. So the lines go as often as they come, too.
fn without_quoted(body: &str) -> &str {
    let mut left = body;
    while quotes_someone(left) {
        let answer = remove_plain_reply_fallback(left);
        if answer.len() == left.len() {
            break;
        }
        left = answer;
    }
    left
}

/// Whether `body` begins as those lines do: `> <@name:server>`, or `> * <@name:server>`
/// before what somebody did. Any other quote is the sender's own.
fn quotes_someone(body: &str) -> bool {
    body.strip_prefix("> ")
        .map(|line| line.strip_prefix("* ").unwrap_or(line))
        .and_then(|line| line.strip_prefix('<')?.split_once('>'))
        .is_some_and(|(who, _)| !who.contains(char::is_whitespace) && UserId::parse(who).is_ok())
}

/// Characters that draw nothing: those that Unicode has every program pass over
/// ("default ignorable"), and the marks around notes between lines.
fn draws_nothing(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// The black flag, and what makes it the flag of England, of Scotland or of Wales: the
/// letters `gbeng`, `gbsct` or `gbwls` as tags, and the tag that ends them. No other flag
/// is written with tags.
const FLAG: char = '\u{1f3f4}';
const FLAGS: [&str; 3] = [
    "\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
    "\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
    "\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
];

/// `text` without the characters that draw nothing, for those who go by the characters of
/// a text and not by what a screen shows of it: nobody who reads it in an app knows that
/// they are there. And whether there were any that ordinary text does not have.
///
/// What ordinary text is written with stays where it changes what is seen ([`is_seen`]):
/// the selector of an emoji (❤️, 1️⃣), the joiners of an emoji (families) or of letters
/// (Persian, Indic scripts), the [`FLAGS`]. What it has besides goes and is not told
/// ([`is_ordinary`]).
pub fn without_hidden(text: &str) -> (Cow<'_, str>, bool) {
    if !text.contains(draws_nothing) {
        return (Cow::Borrowed(text), false);
    }
    let mut shown = String::with_capacity(text.len());
    let mut hidden = false;
    // What was kept last, and that without spaces; and what came last.
    let mut last: Option<char> = None;
    let mut word: Option<char> = None;
    let mut before: Option<char> = None;
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        let after = rest.as_str();
        if c == FLAG
            && let Some((flag, after)) = FLAGS
                .iter()
                .find_map(|flag| Some((flag, after.strip_prefix(flag)?)))
        {
            shown.push(c);
            shown.push_str(flag);
            last = Some(c);
            word = last;
            before = last;
            rest = after.chars();
            continue;
        }
        let next = after.chars().next();
        if !draws_nothing(c) || is_seen(c, last, next) {
            shown.push(c);
            last = Some(c);
            word = last.filter(|c| !c.is_whitespace()).or(word);
        } else if !is_ordinary(c, before, word, next) {
            hidden = true;
        }
        before = Some(c);
    }
    // What was taken out can have stood between marks that now join on one character.
    let shown = crate::text::cap_marks(&shown).into_owned();
    (Cow::Owned(shown), hidden)
}

/// Whether `c`, which draws nothing itself, changes how what stands before it (`last`) or
/// behind it (`next`) is drawn. Only one at a time does, so nothing can be spelled with a
/// row of them, and behind an ordinary letter none does.
fn is_seen(c: char, last: Option<char>, next: Option<char>) -> bool {
    let is = |c: Option<char>, of: fn(char) -> bool| c.is_some_and(of);
    match c {
        // As an emoji or as a plain sign. A digit is one with the box around it.
        '\u{fe0e}' | '\u{fe0f}' => match last {
            Some('0'..='9' | '#' | '*') => next == Some('\u{20e3}'),
            last => is(last, is_sign),
        },
        // The shape of a Mongolian letter, and the last vowel that stands apart.
        '\u{180b}'..='\u{180d}' | '\u{180f}' => is(last, is_mongolian),
        '\u{180e}' => is(last, is_mongolian) && is(next, is_mongolian),
        '\u{200c}' | '\u{200d}' => {
            let after_one = matches!(last, Some('\u{200c}' | '\u{200d}'));
            // Letters that join by themselves, also at the end or the start of a word.
            (!after_one && (is(last, joins_letters) || is(next, joins_letters)))
                // An emoji of several.
                || (c == '\u{200d}'
                    && is(last, |c| is_sign(c) || matches!(c, '\u{fe0e}' | '\u{fe0f}'))
                    && is(next, is_sign))
        }
        _ => false,
    }
}

/// Whether `c` stands in ordinary text behind `before` and in front of `next` though nobody
/// sees it: it only says where a line may break, how letters are set, or which of the
/// shapes of one sign is meant. `word`: the last character before it that is no space.
fn is_ordinary(c: char, before: Option<char>, word: Option<char>, next: Option<char>) -> bool {
    let is = |c: Option<char>, of: fn(char) -> bool| c.is_some_and(of);
    match c {
        // Where a word may be divided: in text that is copied from pages.
        '\u{ad}' => true,
        // Between the words of a script that writes none apart.
        '\u{200b}' => is(word, has_no_spaces) || is(next, has_no_spaces),
        // Two letters that are not to be drawn as one (Auf|lage).
        '\u{200c}' => is(before, char::is_alphabetic) && is(next, char::is_alphabetic),
        // Vowels that Khmer has no letter for, and that old text has.
        '\u{17b4}' | '\u{17b5}' => is(before, |c| matches!(c, '\u{1780}'..='\u{17b3}')),
        // Which shape of a sign is meant, as in the name of a person in Japan.
        '\u{fe00}'..='\u{fe02}' | '\u{e0100}'..='\u{e01ef}' => is(before, is_ideograph),
        _ => false,
    }
}

/// Whether `c` is a sign that is drawn as an emoji or plainly, or an emoji.
fn is_sign(c: char) -> bool {
    matches!(
        c,
        '\u{a9}'
            | '\u{ae}'
            | '\u{203c}'
            | '\u{2049}'
            | '\u{20e3}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2190}'..='\u{21ff}'
            | '\u{2300}'..='\u{23ff}'
            | '\u{24c2}'
            | '\u{25a0}'..='\u{27bf}'
            | '\u{2900}'..='\u{297f}'
            | '\u{2b00}'..='\u{2bff}'
            | '\u{3030}'
            | '\u{303d}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

fn is_mongolian(c: char) -> bool {
    matches!(c, '\u{1820}'..='\u{18aa}')
}

fn is_ideograph(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{3ffff}'
    )
}

/// Whether `c` belongs to a script whose letters change their shape beside each other:
/// Arabic and those like it, those of India, Khmer, Burmese and their neighbours,
/// Mongolian.
fn joins_letters(c: char) -> bool {
    !draws_nothing(c)
        && matches!(
            c,
            '\u{600}'..='\u{8ff}'
                | '\u{900}'..='\u{dff}'
                | '\u{f00}'..='\u{109f}'
                | '\u{1700}'..='\u{18af}'
                | '\u{1900}'..='\u{1cff}'
                | '\u{a800}'..='\u{a8ff}'
                | '\u{a900}'..='\u{aaff}'
                | '\u{abc0}'..='\u{abff}'
                | '\u{fb50}'..='\u{fdff}'
                | '\u{fe70}'..='\u{fefc}'
                | '\u{10a00}'..='\u{10fff}'
                | '\u{11000}'..='\u{11fff}'
                | '\u{1e900}'..='\u{1e95f}'
        )
}

/// Whether `c` belongs to a script that has no spaces between its words: Thai, Lao, Burmese,
/// Khmer and their neighbours, Japanese and Chinese.
fn has_no_spaces(c: char) -> bool {
    is_ideograph(c)
        || matches!(
            c,
            '\u{e00}'..='\u{eff}'
                | '\u{1000}'..='\u{109f}'
                | '\u{1780}'..='\u{17ff}'
                | '\u{1950}'..='\u{19ff}'
                | '\u{1a20}'..='\u{1aaf}'
                | '\u{3001}'..='\u{30ff}'
                | '\u{a9e0}'..='\u{a9ff}'
                | '\u{aa60}'..='\u{aadf}'
        )
}

/// `body` cut to [`MAX_BODY`] bytes at a character, and whether anything was cut.
pub fn bounded_body(mut body: String) -> (String, bool) {
    if body.len() <= MAX_BODY {
        return (body, false);
    }
    let mut end = MAX_BODY;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body.truncate(end);
    (body, true)
}

// ----- the lines `serve` writes ---------------------------------------------------------

pub fn count_line(count: usize) -> String {
    json!({ "ok": true, "count": count }).to_string()
}

pub fn room_line(room: &RoomInfo) -> String {
    json!({ "room": room }).to_string()
}

pub fn sent_line(event_id: &str) -> String {
    json!({ "ok": true, "event_id": event_id }).to_string()
}

/// What stands before the messages of `page`: how many there are, and how far back they go
/// where that is known (see [`Page`]).
pub fn read_line(room_id: &str, page: &Page) -> String {
    let mut line = json!({ "ok": true, "room": room_id, "count": page.messages.len() });
    if page.start {
        line["start"] = true.into();
    }
    if let Some(next) = &page.next {
        line["next"] = next.as_str().into();
    }
    line.to_string()
}

pub fn listening_line(room_id: &str) -> String {
    json!({ "ok": true, "room": room_id }).to_string()
}

pub fn message_line(message: &Msg) -> String {
    json!({ "message": message }).to_string()
}

/// A message was changed as it was asked for.
pub fn edited_line(room_id: &str, event_id: &str) -> String {
    json!({ "ok": true, "room": room_id, "event_id": event_id }).to_string()
}

/// A message has the reaction; `already`: it had it before.
pub fn reacted_line(room_id: &str, event_id: &str, already: bool) -> String {
    json!({ "ok": true, "room": room_id, "event_id": event_id, "already": already }).to_string()
}

/// The message a `download` is about, before anything of its file is fetched, and what
/// the sender calls the file (see [`clean_file_name`]).
pub fn found_line(room_id: &str, message: &Msg, name: Option<&str>) -> String {
    let mut line = json!({ "ok": true, "room": room_id, "message": message });
    if let Some(name) = name {
        line["name"] = name.into();
    }
    line.to_string()
}

/// The line before the bytes of a file: how many follow, and what they are.
pub fn file_line(bytes: usize, mime: &str) -> String {
    json!({ "ok": true, "bytes": bytes, "mime": mime }).to_string()
}

/// `serve` wants the bytes of a file that is to be sent to this room.
pub fn wants_line(room_id: &str, bytes: usize) -> String {
    json!({ "ok": true, "room": room_id, "wants": bytes }).to_string()
}

/// A message that was there before, told again by a `listen` because it changed. The
/// field is outside the message, so that a client that does not know it reads the
/// line as ever (and takes the message for new, as before there was the field).
pub fn changed_line(message: &Msg) -> String {
    json!({ "message": message, "changed": true }).to_string()
}

/// So much came at once that a `listen` is not told all of it: what follows is the
/// newest, and before it something may be missing. A line of its own: a client that
/// does not know it passes over it.
pub fn gap_line() -> String {
    json!({ "gap": true }).to_string()
}

// ----- the lines a client reads ---------------------------------------------------------

/// A header line: its fields if it says `"ok":true`, the refusal if it says
/// `"ok":false`, and `None` if it is neither.
pub fn parse_header(line: &str) -> Option<Result<serde_json::Map<String, Value>, Refusal>> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    match object.get("ok")?.as_bool()? {
        true => Some(Ok(object)),
        false => {
            let code = object
                .get("error")
                .and_then(Value::as_str)
                .and_then(Code::parse)
                .unwrap_or(Code::Failed);
            let message = object
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(Err(Refusal::new(code, clean_line(message, MAX_REASON))))
        }
    }
}

/// What a line after the header holds.
pub enum Item {
    Message(Box<Msg>),
    /// A message that was there before, told again by a `listen` because it changed.
    Changed(Box<Msg>),
    /// Something may be missing before the next message of a `listen`.
    Gap,
    Room(RoomInfo),
    /// The stream has to end.
    End(Refusal),
}

/// A line after the header; `None` if it is none of those.
pub fn parse_item(line: &str) -> Option<Item> {
    let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    // A refusal first: it has a "message" too, which is its sentence.
    if object.contains_key("ok") {
        return match parse_header(line)? {
            Err(refusal) => Some(Item::End(refusal)),
            Ok(_) => None,
        };
    }
    if let Some(message) = object.remove("message") {
        let changed = object.get("changed").and_then(Value::as_bool) == Some(true);
        return serde_json::from_value(message).ok().map(|message| {
            if changed {
                Item::Changed(Box::new(message))
            } else {
                Item::Message(Box::new(message))
            }
        });
    }
    if object.get("gap").and_then(Value::as_bool) == Some(true) {
        return Some(Item::Gap);
    }
    let room = object.remove("room")?;
    serde_json::from_value(room).ok().map(Item::Room)
}

// ----- lines, bounded -------------------------------------------------------------------

/// What [`LineReader::next`] found.
#[derive(PartialEq, Eq)]
pub enum Read {
    Line(String),
    /// The other side closed (what it had begun of a line is dropped).
    Eof,
    /// The line is longer than allowed: where the next one starts is unknown, so the
    /// connection is of no more use.
    TooLong,
    /// A line that is not UTF-8.
    Invalid,
    /// Nothing came for as long as the caller waits between lines.
    Idle,
    /// A line was begun and not finished in time.
    Stalled,
}

/// Hand-written: a line is a request or an answer, with rooms and texts in it.
impl std::fmt::Debug for Read {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Line(line) => write!(f, "Line({} bytes)", line.len()),
            Self::Eof => f.write_str("Eof"),
            Self::TooLong => f.write_str("TooLong"),
            Self::Invalid => f.write_str("Invalid"),
            Self::Idle => f.write_str("Idle"),
            Self::Stalled => f.write_str("Stalled"),
        }
    }
}

/// Reads lines of a bounded length from `reader`, keeping at most that length (and one
/// read) in memory. [`next`](Self::next) may be dropped at any await and called again.
pub struct LineReader<R> {
    reader: R,
    buffer: Vec<u8>,
    /// How far the buffer has been searched for the end of the line.
    searched: usize,
    max: usize,
    /// When the line being read began to arrive.
    began: Option<Instant>,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    pub fn new(reader: R, max: usize) -> Self {
        Self {
            reader,
            buffer: Vec::new(),
            searched: 0,
            max,
            began: None,
        }
    }

    /// The next line, without its end. `idle`: how long to wait for a line to begin
    /// (`None`: for ever). `whole`: how long a line may take from its first byte to
    /// its end (`None`: as long as it likes).
    pub async fn next(
        &mut self,
        idle: Option<Duration>,
        whole: Option<Duration>,
    ) -> std::io::Result<Read> {
        loop {
            if let Some(at) = self.buffer[self.searched..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let end = self.searched + at;
                let mut line: Vec<u8> = self.buffer.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                self.searched = 0;
                // What is left is the start of the next line, which begins now.
                self.began = (!self.buffer.is_empty()).then(Instant::now);
                if line.len() > self.max {
                    return Ok(Read::TooLong);
                }
                return Ok(match String::from_utf8(line) {
                    Ok(line) => Read::Line(line),
                    Err(_) => Read::Invalid,
                });
            }
            self.searched = self.buffer.len();
            if self.buffer.len() > self.max {
                return Ok(Read::TooLong);
            }
            let limit = match self.began {
                Some(began) => whole.map(|whole| whole.saturating_sub(began.elapsed())),
                None => idle,
            };
            let mut chunk = [0u8; 4096];
            let read = match limit {
                Some(limit) => {
                    match tokio::time::timeout(limit, self.reader.read(&mut chunk)).await {
                        Ok(read) => read?,
                        Err(_) if self.began.is_some() => return Ok(Read::Stalled),
                        Err(_) => return Ok(Read::Idle),
                    }
                }
                None => self.reader.read(&mut chunk).await?,
            };
            if read == 0 {
                return Ok(Read::Eof);
            }
            if self.began.is_none() {
                self.began = Some(Instant::now());
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// Exactly `count` bytes that are not a line: those of a file, which follow the
    /// line that says how many there are. `stall`: how long to wait for more of them
    /// each time. An end before the last of them, or a stall, is an error: half a file
    /// is none. (Not to be dropped half-way: what was read by then is gone, and the
    /// connection of no more use.)
    pub async fn bytes(&mut self, count: usize, stall: Duration) -> std::io::Result<Vec<u8>> {
        let there = self.buffer.len().min(count);
        let mut bytes: Vec<u8> = self.buffer.drain(..there).collect();
        self.searched = 0;
        self.began = (!self.buffer.is_empty()).then(Instant::now);
        // As it comes, not `count` at once: that is only what the other side says.
        let mut chunk = vec![0u8; 64 * 1024];
        while bytes.len() < count {
            let most = chunk.len().min(count - bytes.len());
            let read = tokio::time::timeout(stall, self.reader.read(&mut chunk[..most]))
                .await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        Ok(bytes)
    }

    /// Waits until the other side does anything: sends a byte (which stays to be read,
    /// as part of a line or not), closes, or breaks off. For when it has nothing to say.
    /// May be dropped at any time.
    pub async fn stirs(&mut self) {
        if !self.buffer.is_empty() {
            return;
        }
        let mut chunk = [0u8; 64];
        if let Ok(read @ 1..) = self.reader.read(&mut chunk).await {
            self.began = Some(Instant::now());
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// Whether the other side has [stirred](Self::stirs) already, as far as that is
    /// known without waiting.
    pub async fn has_stirred(&mut self) -> bool {
        tokio::time::timeout(Duration::ZERO, self.stirs())
            .await
            .is_ok()
    }

    /// Bytes held that are not a whole line yet.
    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.buffer.len()
    }
}

/// Writes `line` and its end, giving up after `limit`: a reader that does not read
/// must not hold the writer for ever.
pub async fn write_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
    limit: Duration,
) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    let write = async {
        writer.write_all(&bytes).await?;
        writer.flush().await
    };
    match tokio::time::timeout(limit, write).await {
        Ok(result) => result,
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

/// Writes the bytes of a file, in pieces, giving up when one of them is not taken for
/// `stall`.
pub async fn write_bytes<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    stall: Duration,
) -> std::io::Result<()> {
    for piece in bytes.chunks(64 * 1024) {
        match tokio::time::timeout(stall, writer.write_all(piece)).await {
            Ok(wrote) => wrote?,
            Err(_) => return Err(std::io::ErrorKind::TimedOut.into()),
        }
    }
    match tokio::time::timeout(stall, writer.flush()).await {
        Ok(flushed) => flushed,
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

#[cfg(test)]
mod tests;
