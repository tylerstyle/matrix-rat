//! The client's end of the agent socket: a connection to a running `matrix-rat serve`, and what can
//! be asked through it ([`Conn`]). The MCP server (`agent/mcp`) and the commands of the command
//! line use it.
//!
//! A client never opens the profile's store or its lock, and makes no folder: it connects to the
//! socket of a running `serve`, or says that none runs. It checks that the other end is a program
//! of this user, bounds every line it reads, and waits for an answer with a limit. Only who listens
//! to a room ([`Listener`]) waits for as long as it takes.
//!
//! | File | Holds |
//! |---|---|
//! | `client/files.rs` | a file fetched from the room into the user's folder, or given to it |
//! | `client/commands.rs` | the commands `rooms`, `send`, `send-file`, `download`, `read` and `listen` |
//! | `client/args.rs` | the checks of what stands on their command lines |
//!
//! What crosses the socket is in `agent/proto`. What can go wrong, and with which code a command
//! ends then, is in here ([`ClientError`]).

mod args;
mod commands;
mod files;

pub use args::{
    check_caption_arg, check_event_arg, check_from_args, check_reply_arg, check_room_arg, file_arg,
    folder_arg, send_folders_arg, text_arg,
};
pub use commands::{Sender, download, listen, read, rooms, send, send_file};
pub use files::{With, fetch, give};

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::keep::NotKept;
use super::proto::{self, Item, LineReader, Msg, Page, Read, Refusal, Request, RoomInfo};
use super::retry::RetryKey;
use super::socket;

/// How long a client waits for the first line of an answer. `serve` answers or
/// refuses well before (see `serve::Limits`).
const ANSWER: Duration = Duration::from_secs(300);
/// How long a line of an answer may take from its first byte to its end.
const LINE: Duration = Duration::from_secs(30);
/// How long a request may wait to be taken.
const WRITE: Duration = Duration::from_secs(10);
/// How long a download may take in all: a little longer than `serve` gives it, so that
/// its reason is heard.
const DOWNLOAD: Duration = Duration::from_secs(75);
/// The same for sending a file.
pub const UPLOAD: Duration = Duration::from_secs(135);

/// What a command ends with, for the shell.
pub mod exit {
    pub const OK: u8 = 0;
    /// Something went wrong on the way (the connection broke, an answer that cannot
    /// be read).
    pub const FAILED: u8 = 1;
    /// The command line makes no sense. (Also what the argument parser ends with.)
    pub const USAGE: u8 = 2;
    /// No `matrix-rat serve` is running for the profile.
    pub const NOT_RUNNING: u8 = 3;
    /// `serve` refused, or the file is not one to be downloaded; the reason is
    /// printed.
    pub const REFUSED: u8 = 4;
}

const UNREADABLE: &str = "matrix-rat serve sent an answer that cannot be read";

#[derive(Debug)]
pub enum ClientError {
    /// Nobody answers on the profile's socket.
    NotRunning,
    /// `serve` said no.
    Refused(Refusal),
    /// The `serve` that runs is older than what it was asked for.
    Outdated,
    /// The `serve` that runs is from before the [`RetryKey`]s, and was given one.
    NoRetryKeys,
    /// The message is not one whose file is taken: why, without a word of it.
    TurnedDown(String),
    /// The file came and could not be put into its folder.
    NotKept(NotKept),
    /// `serve` had all of a file, and did not say what became of it.
    Unsure,
    /// The other end is not what it should be, or went away.
    Protocol(&'static str),
    Io(std::io::Error),
}

impl ClientError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::NotRunning => exit::NOT_RUNNING,
            Self::Refused(_) | Self::Outdated | Self::NoRetryKeys | Self::TurnedDown(_) => {
                exit::REFUSED
            }
            Self::NotKept(_) | Self::Unsure | Self::Protocol(_) | Self::Io(_) => exit::FAILED,
        }
    }

    /// What the user is told; `profile` is the user's own word for the account.
    pub fn message(&self, profile: &str) -> String {
        match self {
            Self::NotRunning => format!(
                "no `matrix-rat serve` is running for the profile \"{profile}\". Start it \
                 with: matrix-rat --profile {profile} serve"
            ),
            Self::Refused(refusal) => {
                format!("refused ({}): {}", refusal.code.as_str(), refusal.message)
            }
            Self::Outdated => format!(
                "the running `matrix-rat serve` is older than this matrix-rat and cannot do \
                 this. Restart serve with version 1.9 or newer: matrix-rat --profile \
                 {profile} serve"
            ),
            Self::NoRetryKeys => format!(
                "the running `matrix-rat serve` is too old for a retry key; nothing was sent. \
                 Send without one, or restart serve with version 1.9.5 or newer: matrix-rat \
                 --profile {profile} serve"
            ),
            Self::TurnedDown(why) => why.clone(),
            Self::NotKept(why) => why.message(),
            Self::Unsure => "matrix-rat serve did not say whether the file was sent: look \
                             into the room before you send it again"
                .to_owned(),
            Self::Protocol(what) => (*what).to_owned(),
            Self::Io(err) => format!("the connection to matrix-rat serve failed: {err}"),
        }
    }
}

/// A connection to a running `serve`.
pub struct Conn {
    lines: LineReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Conn {
    pub async fn open(socket: &Path) -> Result<Self, ClientError> {
        let stream = match UnixStream::connect(socket).await {
            Ok(stream) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(ClientError::NotRunning);
            }
            Err(err) => return Err(ClientError::Io(err)),
        };
        // The folder is ours alone, so this cannot be anyone else; asked all the same.
        if !socket::peer_is_us(&stream) {
            return Err(ClientError::Protocol(
                "the socket is served by another user; not used",
            ));
        }
        let (reader, writer) = stream.into_split();
        Ok(Self {
            lines: LineReader::new(reader, proto::MAX_REPLY_LINE),
            writer,
        })
    }

    /// The next line of an answer; `idle`: how long to wait for it to begin.
    async fn line(&mut self, idle: Option<Duration>) -> Result<String, ClientError> {
        match self
            .lines
            .next(idle, Some(LINE))
            .await
            .map_err(ClientError::Io)?
        {
            Read::Line(line) => Ok(line),
            Read::Eof => Err(ClientError::Protocol(
                "matrix-rat serve closed the connection",
            )),
            Read::TooLong | Read::Invalid => Err(ClientError::Protocol(UNREADABLE)),
            Read::Idle | Read::Stalled => Err(ClientError::Protocol(
                "matrix-rat serve did not answer in time",
            )),
        }
    }

    /// Sends `request` and reads the header of its answer.
    async fn ask(&mut self, request: &Request) -> Result<Map<String, Value>, ClientError> {
        let wrote = proto::write_line(&mut self.writer, &request.line(), WRITE).await;
        // A `serve` that has no room for us says so and closes, which can make the
        // write fail: what it said is still there to be read.
        let idle = match &wrote {
            Ok(()) => ANSWER,
            Err(_) => Duration::from_secs(1),
        };
        let header = match self.line(Some(idle)).await {
            Ok(line) => proto::parse_header(&line),
            Err(err) => {
                return Err(match wrote {
                    Ok(()) => err,
                    Err(err) => ClientError::Io(err),
                });
            }
        };
        match header {
            Some(Ok(header)) => Ok(header),
            // What this version asks for, every `serve` of its age knows.
            Some(Err(refusal))
                if refusal.code == proto::Code::BadRequest
                    && refusal.message.starts_with(proto::UNKNOWN_OP) =>
            {
                Err(if request.has_key() {
                    ClientError::NoRetryKeys
                } else {
                    ClientError::Outdated
                })
            }
            Some(Err(refusal)) => Err(ClientError::Refused(refusal)),
            None => Err(ClientError::Protocol(UNREADABLE)),
        }
    }

    /// The header of an answer that is asked for with something else than a request.
    async fn answer(&mut self, idle: Duration) -> Result<Map<String, Value>, ClientError> {
        let line = self.line(Some(idle)).await?;
        match proto::parse_header(&line) {
            Some(Ok(header)) => Ok(header),
            Some(Err(refusal)) => Err(ClientError::Refused(refusal)),
            None => Err(ClientError::Protocol(UNREADABLE)),
        }
    }

    /// The lines that follow a header that announced `count` of them.
    async fn items(
        &mut self,
        header: &Map<String, Value>,
        most: usize,
    ) -> Result<Vec<Item>, ClientError> {
        let count = header
            .get("count")
            .and_then(Value::as_u64)
            .filter(|count| *count <= most as u64)
            .ok_or(ClientError::Protocol(UNREADABLE))? as usize;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let line = self.line(Some(ANSWER)).await?;
            match proto::parse_item(&line) {
                Some(Item::End(refusal)) => return Err(ClientError::Refused(refusal)),
                Some(item) => items.push(item),
                None => {
                    return Err(ClientError::Protocol(UNREADABLE));
                }
            }
        }
        Ok(items)
    }

    /// The rooms the account is in.
    pub async fn rooms(&mut self) -> Result<Vec<RoomInfo>, ClientError> {
        let header = self.ask(&Request::Rooms).await?;
        let items = self.items(&header, proto::MAX_ROOMS).await?;
        Ok(items
            .into_iter()
            .filter_map(|item| match item {
                Item::Room(room) => Some(room),
                Item::Message(_) | Item::Changed(_) | Item::Gap | Item::End(_) => None,
            })
            .collect())
    }

    /// Sends `text` to `room`; the id of the event it became. With a `key` the same may be
    /// sent again with the same key, and is there once: so it is with all that takes one.
    pub async fn send(
        &mut self,
        room: &str,
        text: &str,
        key: Option<&RetryKey>,
    ) -> Result<String, ClientError> {
        self.sent(&Request::Send {
            room: room.to_owned(),
            text: text.to_owned(),
            key: key.cloned(),
        })
        .await
    }

    /// Sends `text` to `room` as an answer to its message `event_id`; the id of the
    /// event it became.
    pub async fn reply(
        &mut self,
        room: &str,
        event_id: &str,
        text: &str,
        key: Option<&RetryKey>,
    ) -> Result<String, ClientError> {
        self.sent(&Request::Reply {
            room: room.to_owned(),
            event_id: event_id.to_owned(),
            text: text.to_owned(),
            key: key.cloned(),
        })
        .await
    }

    async fn sent(&mut self, request: &Request) -> Result<String, ClientError> {
        let header = self.ask(request).await?;
        header
            .get("event_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(ClientError::Protocol(UNREADABLE))
    }

    /// Makes the account's own message `event_id`, which begins with `signature`, say
    /// `text`, which does too; the room's id.
    pub async fn edit(
        &mut self,
        room: &str,
        event_id: &str,
        signature: &str,
        text: &str,
        key: Option<&RetryKey>,
    ) -> Result<String, ClientError> {
        let header = self
            .ask(&Request::Edit {
                room: room.to_owned(),
                event_id: event_id.to_owned(),
                signature: signature.to_owned(),
                text: text.to_owned(),
                key: key.cloned(),
            })
            .await?;
        room_of(&header)
    }

    /// Adds the reaction `key` to the message `event_id`: the room's id, and whether
    /// the reaction was there before.
    pub async fn react(
        &mut self,
        room: &str,
        event_id: &str,
        key: &str,
    ) -> Result<(String, bool), ClientError> {
        let header = self
            .ask(&Request::React {
                room: room.to_owned(),
                event_id: event_id.to_owned(),
                key: key.to_owned(),
            })
            .await?;
        let already = header
            .get("already")
            .and_then(Value::as_bool)
            .ok_or(ClientError::Protocol(UNREADABLE))?;
        Ok((room_of(&header)?, already))
    }

    /// Asks which message `event_id` is, to have its file. Nothing of the file is
    /// fetched before [`Offer::take`]; an offer that is dropped is turned down.
    pub async fn offer(mut self, room: &str, event_id: &str) -> Result<Offer, ClientError> {
        let header = self
            .ask(&Request::Download {
                room: room.to_owned(),
                event_id: event_id.to_owned(),
            })
            .await?;
        let message: Msg = header
            .get("message")
            .and_then(|message| serde_json::from_value(message.clone()).ok())
            // The one that was asked for: it is what the judgement is about.
            .filter(|message: &Msg| message.event_id == event_id)
            .ok_or(ClientError::Protocol(UNREADABLE))?;
        Ok(Offer {
            room_id: room_of(&header)?,
            message,
            name: header
                .get("name")
                .and_then(Value::as_str)
                .and_then(proto::clean_file_name),
            conn: self,
        })
    }

    /// The latest `limit` messages of `room`, oldest first, with the room's id.
    pub async fn read(
        &mut self,
        room: &str,
        limit: usize,
    ) -> Result<(String, Vec<Msg>), ClientError> {
        let (room_id, page) = self
            .messages(&Request::Read {
                room: room.to_owned(),
                limit,
            })
            .await?;
        Ok((room_id, page.messages))
    }

    /// The `limit` messages of `room` that stand before `before`, with the room's id. They
    /// say what they said when they were sent, unless the server sends an edit along: one
    /// that stands behind `before` is not among them. [`Self::look_up`] has it.
    pub async fn page(
        &mut self,
        room: &str,
        before: &str,
        limit: usize,
    ) -> Result<(String, Page), ClientError> {
        self.messages(&Request::Page {
            room: room.to_owned(),
            before: before.to_owned(),
            limit,
        })
        .await
    }

    /// The message `event_id` of `room` as it stands now, with its last edit. Refused if
    /// that cannot be found out.
    pub async fn look_up(self, room: &str, event_id: &str) -> Result<Msg, ClientError> {
        // (The first half of a download, which every `serve` that has pages knows.)
        Ok(self.offer(room, event_id).await?.message)
    }

    async fn messages(&mut self, request: &Request) -> Result<(String, Page), ClientError> {
        let header = self.ask(request).await?;
        let room_id = room_of(&header)?;
        let items = self.items(&header, proto::READ_MAX).await?;
        let messages = items
            .into_iter()
            .filter_map(|item| match item {
                Item::Message(message) => Some(*message),
                Item::Changed(_) | Item::Gap | Item::Room(_) | Item::End(_) => None,
            })
            .collect();
        let page = Page {
            messages,
            start: header.get("start").and_then(Value::as_bool) == Some(true),
            next: header
                .get("next")
                .and_then(Value::as_str)
                .filter(|next| proto::check_event("next", next).is_ok())
                .map(str::to_owned),
        };
        Ok((room_id, page))
    }

    /// Listens to `room`: when this returns, everything that happens in the room
    /// from now on comes through the stream.
    pub async fn listen(mut self, room: &str) -> Result<Listener, ClientError> {
        let header = self
            .ask(&Request::Listen {
                room: room.to_owned(),
            })
            .await?;
        Ok(Listener {
            room_id: room_of(&header)?,
            conn: self,
        })
    }
}

fn room_of(header: &Map<String, Value>) -> Result<String, ClientError> {
    header
        .get("room")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ClientError::Protocol(UNREADABLE))
}

/// A message with a file that is there to be fetched. Dropped, it is turned down: the
/// connection closes, and `serve` fetches nothing.
pub struct Offer {
    conn: Conn,
    pub room_id: String,
    pub message: Msg,
    /// What the sender calls the file: something to show, never to name a file by.
    pub name: Option<String>,
}

impl Offer {
    /// The bytes of the file, all of them.
    pub async fn take(mut self) -> Result<Vec<u8>, ClientError> {
        proto::write_line(&mut self.conn.writer, &proto::fetch_line(), WRITE)
            .await
            .map_err(ClientError::Io)?;
        let header = self.conn.answer(DOWNLOAD).await?;
        // (What `serve` says the file is, is not asked: the bytes say it here too.)
        let count = header
            .get("bytes")
            .and_then(Value::as_u64)
            .filter(|count| *count <= proto::MAX_FILE as u64)
            .ok_or(ClientError::Protocol(UNREADABLE))?;
        self.conn
            .lines
            .bytes(count as usize, LINE)
            .await
            .map_err(|_| ClientError::Protocol("the file did not arrive whole"))
    }
}

/// What a [`Listener`] is told.
#[derive(PartialEq, Eq, Debug)]
pub enum Told {
    /// New at the room's end (or changed, and `serve` is of a version that does not
    /// say).
    New(Msg),
    /// There before, and told again because it changed.
    Changed(Msg),
    /// So much came at once that something may be missing before what is told next.
    Gap,
}

/// A room being listened to.
pub struct Listener {
    conn: Conn,
    room_id: String,
}

impl Listener {
    pub fn room_id(&self) -> &str {
        &self.room_id
    }

    /// The next message that is new or has changed; waits for as long as it takes.
    /// An error is the end of the stream. May be dropped while waiting and called
    /// again.
    pub async fn next(&mut self) -> Result<Msg, ClientError> {
        loop {
            match self.next_told().await? {
                Told::New(message) | Told::Changed(message) => return Ok(message),
                Told::Gap => {}
            }
        }
    }

    /// [`Self::next`], with what else there is to know of it.
    pub async fn next_told(&mut self) -> Result<Told, ClientError> {
        loop {
            let line = self.conn.line(None).await?;
            match proto::parse_item(&line) {
                Some(Item::Message(message)) => return Ok(Told::New(*message)),
                Some(Item::Changed(message)) => return Ok(Told::Changed(*message)),
                Some(Item::Gap) => return Ok(Told::Gap),
                Some(Item::End(refusal)) => return Err(ClientError::Refused(refusal)),
                // A line of a kind a newer `serve` may send.
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
