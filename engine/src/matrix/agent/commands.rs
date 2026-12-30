//! What `serve` can ask of the worker, and what the worker tells it: each request has a number,
//! which its answer quotes. Neither shows a room, a text or a reason in `Debug`.
//!
//! How a request is carried out is in the [`Agent`](super::Agent) and in the files beside this one.

use anyhow::Result;

use super::single::{Found, HeldFile};
use super::upload::FileToSend;
use crate::agent::proto::{Msg, Page};
use crate::agent::retry::RetryKey;
use crate::logsafe;

/// What `serve` asks for. A `key`: the client may ask for the same again, and it is to be
/// in the room once ([`number`](super::number)).
pub enum AgentCmd {
    /// Send a text to a joined room, without the send queue: the answer
    /// ([`AgentEvent::Sent`]) says whether the server has it.
    Send {
        request: u64,
        room_id: String,
        /// Sent with the composer's Markdown and none of its slash commands.
        text: String,
        key: Option<RetryKey>,
    },
    /// The latest `limit` messages of a joined room, oldest first; answered with
    /// [`AgentEvent::Read`].
    Read {
        request: u64,
        room_id: String,
        limit: usize,
    },
    /// Tell the newest messages of a joined room now and on every change
    /// ([`AgentEvent::Watched`]), until [`AgentCmd::Unwatch`] or
    /// [`AgentEvent::WatchEnded`].
    Watch {
        room_id: String,
    },
    Unwatch {
        room_id: String,
    },
    /// Send a text as an answer to a message of the room; answered with
    /// [`AgentEvent::Sent`].
    Reply {
        request: u64,
        room_id: String,
        event_id: String,
        text: String,
        key: Option<RetryKey>,
    },
    /// The `limit` messages before one of a joined room's, oldest first; answered with
    /// [`AgentEvent::Read`].
    Page {
        request: u64,
        room_id: String,
        before: String,
        limit: usize,
    },
    /// Change a message of the account's own that begins with `signature` to say
    /// `text`; answered with [`AgentEvent::Sent`] (the id is the edit's).
    Edit {
        request: u64,
        room_id: String,
        event_id: String,
        signature: String,
        text: String,
        key: Option<RetryKey>,
    },
    /// Add a reaction to a message; answered with [`AgentEvent::Reacted`].
    React {
        request: u64,
        room_id: String,
        event_id: String,
        key: String,
    },
    /// Tell a message and what file it holds, fetching nothing of the file; answered
    /// with [`AgentEvent::Found`].
    Find {
        request: u64,
        room_id: String,
        event_id: String,
    },
    /// Fetch a file that was found; answered with [`AgentEvent::Fetched`].
    Fetch {
        request: u64,
        file: HeldFile,
    },
    /// Send a file; answered with [`AgentEvent::Sent`].
    Upload {
        request: u64,
        room_id: String,
        file: Box<FileToSend>,
    },
    /// Nobody waits for the answer to this [`AgentCmd::Find`], [`AgentCmd::Fetch`] or
    /// [`AgentCmd::Upload`] any more: it is stopped, and not answered. (A file whose
    /// message is with the server by then may be in the room.)
    GiveUp {
        request: u64,
    },
}

/// Never prints a room or a text.
impl std::fmt::Debug for AgentCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl AgentCmd {
    /// `ids`: with the room's id, which only tests may ask for.
    pub(in crate::matrix) fn shown(&self, ids: bool) -> String {
        let id = |id: &str| ids.then(|| id.to_owned());
        let request = |request: &u64| Some(format!("request {request}"));
        let (name, parts) = match self {
            Self::Send {
                request: r,
                room_id,
                ..
            } => ("Send", vec![request(r), id(room_id)]),
            Self::Read {
                request: r,
                room_id,
                limit,
            } => (
                "Read",
                vec![request(r), id(room_id), Some(format!("limit {limit}"))],
            ),
            Self::Watch { room_id } => ("Watch", vec![id(room_id)]),
            Self::Unwatch { room_id } => ("Unwatch", vec![id(room_id)]),
            Self::Reply {
                request: r,
                room_id,
                event_id,
                ..
            } => ("Reply", vec![request(r), id(room_id), id(event_id)]),
            Self::Page {
                request: r,
                room_id,
                before,
                limit,
            } => (
                "Page",
                vec![
                    request(r),
                    id(room_id),
                    id(before),
                    Some(format!("limit {limit}")),
                ],
            ),
            Self::Edit {
                request: r,
                room_id,
                event_id,
                ..
            } => ("Edit", vec![request(r), id(room_id), id(event_id)]),
            Self::React {
                request: r,
                room_id,
                event_id,
                ..
            } => ("React", vec![request(r), id(room_id), id(event_id)]),
            Self::Find {
                request: r,
                room_id,
                event_id,
            } => ("Find", vec![request(r), id(room_id), id(event_id)]),
            Self::Fetch { request: r, .. } => ("Fetch", vec![request(r)]),
            Self::Upload {
                request: r,
                room_id,
                file,
            } => (
                "Upload",
                vec![
                    request(r),
                    id(room_id),
                    Some(format!("{} bytes", file.bytes.len())),
                ],
            ),
            Self::GiveUp { request: r } => ("GiveUp", vec![request(r)]),
        };
        logsafe::shape(name, parts)
    }
}

pub enum AgentEvent {
    /// Outcome of [`AgentCmd::Send`] and all else that is sent: the id of the event, or
    /// a reason for the caller.
    Sent {
        request: u64,
        result: Result<String, String>,
    },
    /// Outcome of [`AgentCmd::Read`] and of [`AgentCmd::Page`]; only the second says how
    /// far back it goes.
    Read {
        request: u64,
        result: Result<Page, String>,
    },
    /// The newest messages of a watched room (at most [`WATCH_TAIL`](super::watching::WATCH_TAIL)),
    /// oldest first: sent once when the watch begins and again whenever its timeline changes.
    Watched { room_id: String, messages: Vec<Msg> },
    /// The room is not watched (any more); the reason is for the caller.
    WatchEnded { room_id: String, reason: String },
    /// Outcome of [`AgentCmd::React`]: whether the reaction was there before.
    Reacted {
        request: u64,
        result: Result<bool, String>,
    },
    /// Outcome of [`AgentCmd::Find`].
    Found {
        request: u64,
        result: Result<Box<Found>, String>,
    },
    /// Outcome of [`AgentCmd::Fetch`]: the file, decrypted and checked, of at most
    /// [`proto::MAX_FILE`](crate::agent::proto::MAX_FILE) bytes.
    Fetched {
        request: u64,
        result: Result<Vec<u8>, String>,
    },
}

/// Never prints a room, an event, a message or the reason of a failure.
impl std::fmt::Debug for AgentEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl AgentEvent {
    /// `full`: with ids and reasons, which only tests may ask for.
    pub(in crate::matrix) fn shown(&self, full: bool) -> String {
        let text = |text: &str| full.then(|| text.to_owned());
        let request = |request: &u64| Some(format!("request {request}"));
        let (name, parts) = match self {
            Self::Sent { request: r, result } => (
                "Sent",
                vec![
                    request(r),
                    Some(format!("ok: {}", result.is_ok())),
                    match result {
                        Ok(event_id) => text(event_id),
                        Err(reason) => text(reason),
                    },
                ],
            ),
            Self::Read { request: r, result } => (
                "Read",
                vec![
                    request(r),
                    Some(match result {
                        Ok(page) => format!("{} messages", page.messages.len()),
                        Err(_) => "ok: false".to_owned(),
                    }),
                    match result {
                        Ok(_) => None,
                        Err(reason) => text(reason),
                    },
                ],
            ),
            Self::Watched { room_id, messages } => (
                "Watched",
                vec![text(room_id), Some(format!("{} messages", messages.len()))],
            ),
            Self::WatchEnded { room_id, reason } => {
                ("WatchEnded", vec![text(room_id), text(reason)])
            }
            Self::Reacted { request: r, result } => (
                "Reacted",
                vec![
                    request(r),
                    Some(format!("ok: {}", result.is_ok())),
                    result.as_ref().err().and_then(|reason| text(reason)),
                ],
            ),
            Self::Found { request: r, result } => (
                "Found",
                vec![
                    request(r),
                    Some(format!("ok: {}", result.is_ok())),
                    match result {
                        Ok(found) => text(&found.message.event_id),
                        Err(reason) => text(reason),
                    },
                ],
            ),
            Self::Fetched { request: r, result } => (
                "Fetched",
                vec![
                    request(r),
                    Some(match result {
                        Ok(bytes) => format!("{} bytes", bytes.len()),
                        Err(_) => "ok: false".to_owned(),
                    }),
                    result.as_ref().err().and_then(|reason| text(reason)),
                ],
            ),
        };
        logsafe::shape(name, parts)
    }
}

#[cfg(test)]
mod tests;
