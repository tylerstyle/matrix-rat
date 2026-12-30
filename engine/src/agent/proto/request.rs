//! What a client may ask for, read from its line and written as one. Whatever is in the line is
//! checked here before anybody acts on it.

use serde_json::{Value, json};

use super::checks::{check_caption, check_event, check_key, check_room, check_signed, check_text};
use super::clean::file_name;
use super::refusal::Refusal;
use super::{MAX_FILE, READ_DEFAULT, READ_MAX};
use crate::agent::retry::RetryKey;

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
    /// `signature` (see [`signature`](super::signature)), and so must the new text.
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
    /// The signature of the agent whose file it is (see [`signature`](super::signature)). `None`: nobody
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

#[cfg(test)]
mod tests;
