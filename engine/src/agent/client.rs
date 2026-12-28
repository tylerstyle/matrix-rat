//! The client's end of the agent socket, and the commands `send`, `read`, `listen`,
//! `download` and `send-file`.
//!
//! A client never opens the profile's store or its lock, and makes no folder: it
//! connects to the socket of a running `matrix-rat serve`, or says that none runs.
//! It checks that the other end is a program of this user, bounds every line it
//! reads, and waits for an answer with a limit.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::filetype;
use super::keep::{Folder, NotKept};
use super::proto::{
    self, Item, LineReader, Msg, Page, Read, Refusal, Request, RoomInfo, Standing, Trust, Upload,
};
use super::retry::RetryKey;
use super::socket;
use super::take::{self, Folders, Taken};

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

/// A file that was downloaded and saved.
#[derive(PartialEq, Eq, serde::Serialize)]
pub struct Saved {
    pub saved_path: PathBuf,
    /// What it is, by its bytes.
    pub mime: &'static str,
    pub bytes: usize,
    /// Of a picture, as it is shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// What the sender calls it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Hand-written: where the user's files are, and what they are called, is private.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("mime", &self.mime)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

/// Fetches the file of the message `event_id` of `room` and saves it in `folder`, if
/// the message is the word of one of `users`: end-to-end encrypted, from a device and
/// an identity that are verified. There is no way to ask for less than that here: a
/// file ends up on the user's disk. Returns the room's id as well.
pub async fn fetch(
    socket: &Path,
    room: &str,
    event_id: &str,
    users: &[String],
    folder: &Arc<Folder>,
) -> Result<(String, Saved), ClientError> {
    let got = async {
        let offer = Conn::open(socket).await?.offer(room, event_id).await?;
        // The judgement is about the very message whose file `serve` holds ready.
        match offer.message.standing_among(users, Trust::Verified) {
            Standing::Theirs => {}
            Standing::Doubted(why) => {
                return Err(ClientError::TurnedDown(format!(
                    "the message names the user as its sender but could not be taken as \
                     theirs ({}); its file was not fetched",
                    proto::clean_line(why, 64)
                )));
            }
            Standing::Other => {
                return Err(ClientError::TurnedDown(
                    "the message is not the user's; only files from the user are fetched"
                        .to_owned(),
                ));
            }
        }
        let (room_id, name) = (offer.room_id.clone(), offer.name.clone());
        Ok((room_id, name, offer.take().await?))
    };
    let (room_id, name, bytes) = tokio::time::timeout(DOWNLOAD, got)
        .await
        .map_err(|_| ClientError::Protocol("the download took too long"))??;
    let saved = save(folder.clone(), event_id.to_owned(), name, bytes).await?;
    Ok((room_id, saved))
}

/// Puts a file into the folder. When this is dropped before it is through (the call
/// was cancelled), nothing of the file stays.
async fn save(
    folder: Arc<Folder>,
    event_id: String,
    name: Option<String>,
    bytes: Vec<u8>,
) -> Result<Saved, ClientError> {
    struct Waiting(Arc<AtomicBool>);
    impl Drop for Waiting {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let waiting = Waiting(Arc::default());
    let unwanted = waiting.0.clone();
    // The disk is waited for on a thread of its own.
    let saved = tokio::task::spawn_blocking(move || {
        let kind = filetype::of(&bytes);
        let saved_path = folder.keep(&event_id, kind.ending, &bytes, &unwanted)?;
        let size = filetype::picture_size(&bytes);
        Ok(Saved {
            saved_path,
            mime: kind.mime,
            bytes: bytes.len(),
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
            name,
        })
    });
    saved
        .await
        .unwrap_or(Err(NotKept::Unwanted))
        .map_err(ClientError::NotKept)
}

/// What is said with a file that is sent.
#[derive(Clone, Copy, Default)]
pub struct With<'a> {
    /// The signature of the agent that sends it; `None`: nobody signs.
    pub signature: Option<&'a str>,
    /// With a signature it begins with that.
    pub caption: Option<&'a str>,
    /// The message of the room that the file answers.
    pub reply_to: Option<&'a str>,
    /// The same file may be sent again with the same key, and is there once.
    pub key: Option<&'a RetryKey>,
}

/// Hand-written: what is said is private.
impl std::fmt::Debug for With<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("With")
            .field("signature", &self.signature.is_some())
            .field("caption", &self.caption.is_some())
            .field("reply_to", &self.reply_to.is_some())
            .field("key", &self.key.is_some())
            .finish()
    }
}

/// Sends `file` to `room`: the room's id, and that of the event it became. Dropped
/// before it is through, the connection ends, and `serve` stops as well.
pub async fn give(
    socket: &Path,
    room: &str,
    with: With<'_>,
    file: Taken,
) -> Result<(String, String), ClientError> {
    // Whether `serve` has all of it: before that nothing can have been sent.
    let whole = AtomicBool::new(false);
    let given = async {
        let mut conn = Conn::open(socket).await?;
        let request = Request::Upload(Upload {
            room: room.to_owned(),
            name: file.name,
            bytes: file.bytes.len(),
            signature: with.signature.map(str::to_owned),
            caption: with.caption.map(str::to_owned),
            reply_to: with.reply_to.map(str::to_owned),
            key: with.key.cloned(),
        });
        let header = conn.ask(&request).await?;
        let room_id = room_of(&header)?;
        let wants = header.get("wants").and_then(Value::as_u64);
        if wants != Some(file.bytes.len() as u64) {
            return Err(ClientError::Protocol(UNREADABLE));
        }
        let wrote = proto::write_bytes(&mut conn.writer, &file.bytes, WRITE).await;
        if wrote.is_err() {
            // It may have said why before it closed.
            return Err(match conn.answer(Duration::from_secs(1)).await {
                Err(ClientError::Refused(refusal)) => ClientError::Refused(refusal),
                _ => ClientError::Protocol(
                    "matrix-rat serve closed the connection before it had all of the file; \
                     nothing was sent",
                ),
            });
        }
        whole.store(true, Ordering::Relaxed);
        let event_id = match conn.answer(UPLOAD).await {
            Ok(header) => header
                .get("event_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Err(ClientError::Refused(refusal)) => return Err(ClientError::Refused(refusal)),
            Err(_) => None,
        };
        Ok((room_id, event_id.ok_or(ClientError::Unsure)?))
    };
    match tokio::time::timeout(UPLOAD, given).await {
        Ok(given) => given,
        Err(_) if whole.load(Ordering::Relaxed) => Err(ClientError::Unsure),
        Err(_) => Err(ClientError::Protocol(
            "sending the file took too long; nothing was sent",
        )),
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

// ----- the commands ---------------------------------------------------------------------

/// `--from`: the accounts of the user (one or more), and how much it takes for a
/// message to count as that user's. Each account is held to that on its own.
#[derive(Clone, Copy)]
pub struct Sender<'a> {
    pub users: &'a [String],
    pub trust: Trust,
}

impl<'a> Sender<'a> {
    /// `--from` as it was given: `None` when it was not (no user: every message is
    /// printed).
    pub fn of(users: &'a [String], trust: Trust) -> Option<Self> {
        (!users.is_empty()).then_some(Self { users, trust })
    }
}

/// Hand-written: the accounts are private; how many there are is not.
impl std::fmt::Debug for Sender<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("users", &self.users.len())
            .field("trust", &self.trust)
            .finish()
    }
}

/// What a message is to a command: printed without `--from`; with it, only what
/// counts as that user's, while what names the user and does not count is told apart
/// from what is someone else's.
fn standing<'a>(message: &'a Msg, from: Option<Sender<'_>>) -> Standing<'a> {
    match from {
        None => Standing::Theirs,
        Some(sender) => message.standing_among(sender.users, sender.trust),
    }
}

/// Checks a `--room` argument; the complaint is for the user.
pub fn check_room_arg(room: &str) -> Result<(), String> {
    proto::check_room(room).map_err(|_| {
        format!(
            "--room needs a room id, a room name or a room address (at most {} bytes)",
            proto::MAX_ROOM
        )
    })
}

/// Checks a `--from` argument.
pub fn check_from_arg(from: &str) -> Result<(), String> {
    match matrix_sdk::ruma::UserId::parse(from) {
        Ok(_) if from.starts_with('@') => Ok(()),
        _ => Err("--from needs a full Matrix user id, like @you:example.org".to_owned()),
    }
}

/// Checks every `--from` (it may be given once for each account of the user). The
/// same account twice is refused: more likely a slip where another one was meant
/// than something to pass over.
pub fn check_from_args(from: &[String]) -> Result<(), String> {
    for (at, user) in from.iter().enumerate() {
        check_from_arg(user)?;
        if from[..at].contains(user) {
            return Err("--from names the same account twice".to_owned());
        }
    }
    Ok(())
}

/// Checks the argument of `download`, the id of an event.
pub fn check_event_arg(event_id: &str) -> Result<(), String> {
    proto::check_event("event_id", event_id).map_err(|_| {
        "download needs the id of a message, like $abc…, as `read` prints it".to_owned()
    })
}

/// Checks the `--reply-to` of a `send-file`.
pub fn check_reply_arg(event_id: &str) -> Result<(), String> {
    proto::check_event("reply_to", event_id).map_err(|_| {
        "--reply-to needs the id of a message, like $abc…, as `read` prints it".to_owned()
    })
}

/// Checks the `--caption` of a `send-file`.
pub fn check_caption_arg(caption: &str) -> Result<(), String> {
    proto::check_caption(None, Some(caption)).map_err(|_| {
        format!(
            "--caption needs some text, at most {} bytes",
            proto::MAX_TEXT
        )
    })
}

/// Reads the file of a `send-file`.
pub fn file_arg(path: &Path) -> Result<Taken, String> {
    take::file(path).map_err(|why| format!("nothing was sent: {}", why.message()))
}

/// Opens the folders of `--send-dir`, which all have to be there; `None` without one.
pub fn send_folders_arg(dirs: &[PathBuf]) -> Result<Option<Arc<Folders>>, String> {
    if dirs.is_empty() {
        return Ok(None);
    }
    Folders::open(dirs)
        .map(|folders| Some(Arc::new(folders)))
        .map_err(|why| format!("--send-dir: {why}"))
}

/// Opens the folder of a `--dir` or `--media-dir`, which has to be there.
pub fn folder_arg(option: &str, dir: &Path) -> Result<Arc<Folder>, String> {
    Folder::open(dir)
        .map(Arc::new)
        .map_err(|why| format!("{option}: {why}"))
}

/// The text of a `send`: the words of the command line, or with `-` what standard
/// input holds (without the line end a shell adds).
pub fn text_arg(words: &[String], stdin: &mut impl std::io::Read) -> Result<String, String> {
    use std::io::Read as _;
    let refused = || {
        format!(
            "send needs some text, at most {} bytes (as words, or `-` to read it \
             from standard input)",
            proto::MAX_TEXT
        )
    };
    let text = if words.len() == 1 && words[0] == "-" {
        let mut bytes = Vec::new();
        stdin
            .take(proto::MAX_TEXT as u64 + 2)
            .read_to_end(&mut bytes)
            .map_err(|err| format!("could not read the text from standard input: {err}"))?;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        // Too long first: where the reading stopped, a character may be cut in two.
        if bytes.len() > proto::MAX_TEXT {
            return Err(refused());
        }
        String::from_utf8(bytes)
            .map_err(|_| "the text on standard input is not UTF-8".to_owned())?
    } else {
        words.join(" ")
    };
    proto::check_text(&text).map_err(|_| refused())?;
    Ok(text)
}

/// `matrix-rat rooms`: prints the rooms the account is in, a line of JSON each.
pub async fn rooms(socket: &Path, out: &mut impl Write) -> Result<(), ClientError> {
    for room in Conn::open(socket).await?.rooms().await? {
        let line = serde_json::to_string(&room)
            .map_err(|_| ClientError::Protocol("a room that cannot be written"))?;
        print_line(out, &line)?;
    }
    Ok(())
}

/// `matrix-rat send`: prints the id of the sent event as a line of JSON.
pub async fn send(
    socket: &Path,
    room: &str,
    text: &str,
    out: &mut impl Write,
) -> Result<(), ClientError> {
    let event_id = Conn::open(socket).await?.send(room, text, None).await?;
    let line = serde_json::json!({ "event_id": event_id }).to_string();
    print_line(out, &line)
}

/// `matrix-rat send-file`: sends a file and prints the id of its event as a line of
/// JSON.
pub async fn send_file(
    socket: &Path,
    room: &str,
    with: With<'_>,
    file: Taken,
    out: &mut impl Write,
) -> Result<(), ClientError> {
    let (_, event_id) = give(socket, room, with, file).await?;
    let line = serde_json::json!({ "event_id": event_id }).to_string();
    print_line(out, &line)
}

/// `matrix-rat download`: saves the file of a message of the user's in `folder` and
/// prints where, and what it is, as a line of JSON.
pub async fn download(
    socket: &Path,
    room: &str,
    event_id: &str,
    users: &[String],
    folder: &Arc<Folder>,
    out: &mut impl Write,
) -> Result<(), ClientError> {
    let (_, saved) = fetch(socket, room, event_id, users, folder).await?;
    let line = serde_json::to_string(&saved)
        .map_err(|_| ClientError::Protocol("a path that cannot be written"))?;
    print_line(out, &line)
}

/// `matrix-rat read`: prints the latest `limit` messages, oldest first, a line of
/// JSON each. With `from`: of what counts as that user's (from any of the accounts
/// named) among the latest
/// [`proto::READ_MAX`] of the room; if messages that name the user were left out
/// because they do not count, `notes` (standard error) is told how many, without a
/// word of what they say.
pub async fn read(
    socket: &Path,
    room: &str,
    limit: usize,
    from: Option<Sender<'_>>,
    out: &mut impl Write,
    notes: &mut impl Write,
) -> Result<(), ClientError> {
    let asked = if from.is_some() {
        proto::READ_MAX
    } else {
        limit
    };
    let (_, messages) = Conn::open(socket).await?.read(room, asked).await?;
    let mut kept: Vec<&Msg> = Vec::new();
    let mut left_out = 0usize;
    for message in &messages {
        match standing(message, from) {
            Standing::Theirs => kept.push(message),
            Standing::Doubted(_) => left_out += 1,
            Standing::Other => {}
        }
    }
    for message in &kept[kept.len().saturating_sub(limit)..] {
        print_message(out, message)?;
    }
    if left_out > 0 {
        let _ = writeln!(
            notes,
            "matrix-rat: {left_out} of the messages that name this user as sender were left \
             out: they could not be verified as theirs (read without --from to see them \
             and why; --allow-unverified takes them)"
        );
    }
    Ok(())
}

/// `matrix-rat listen`: prints every message that is new or has changed, a line of
/// JSON each, until the stream ends or nobody reads the output any more. With `from`:
/// only what counts as that user's; a message that names the user and does not count
/// is noted on `notes` (standard error) with the reason and nothing of what it says.
pub async fn listen(
    socket: &Path,
    room: &str,
    from: Option<Sender<'_>>,
    out: &mut impl Write,
    notes: &mut impl Write,
) -> Result<(), ClientError> {
    let mut listener = Conn::open(socket).await?.listen(room).await?;
    loop {
        let message = listener.next().await?;
        match standing(&message, from) {
            Standing::Theirs => match print_message(out, &message) {
                // `listen … | head -1`: done.
                Err(ClientError::Io(err)) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                    return Ok(());
                }
                other => other?,
            },
            Standing::Doubted(why) => {
                let _ = writeln!(
                    notes,
                    "matrix-rat: a message that names this user as sender was left out: {why}"
                );
            }
            Standing::Other => {}
        }
    }
}

fn print_message(out: &mut impl Write, message: &Msg) -> Result<(), ClientError> {
    let line = serde_json::to_string(message)
        .map_err(|_| ClientError::Protocol("a message that cannot be written"))?;
    print_line(out, &line)
}

fn print_line(out: &mut impl Write, line: &str) -> Result<(), ClientError> {
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(ClientError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(sender: &str, own: bool) -> Msg {
        Msg {
            event_id: "$e".into(),
            sender: sender.into(),
            sender_name: "name".into(),
            timestamp_ms: 1,
            kind: "text".into(),
            body: "hello".into(),
            edited: false,
            own,
            truncated: false,
            hidden_characters: false,
            warning: None,
            verified: true,
            untrusted: None,
            reply_to: None,
            media: None,
            reactions: Vec::new(),
        }
    }

    fn strict(users: &[String]) -> Option<Sender<'_>> {
        Some(Sender {
            users,
            trust: Trust::Verified,
        })
    }

    fn lax(users: &[String]) -> Option<Sender<'_>> {
        Some(Sender {
            users,
            trust: Trust::AllowUnverified,
        })
    }

    fn accounts(users: &[&str]) -> Vec<String> {
        users.iter().map(|user| (*user).to_owned()).collect()
    }

    #[test]
    fn from_keeps_what_counts_as_that_users_and_never_the_accounts_own() {
        let (ann_only, bot_only) = (
            accounts(&["@ann:example.org"]),
            accounts(&["@bot:example.org"]),
        );
        let ann = message("@ann:example.org", false);
        let bob = message("@bob:example.org", false);
        let own = message("@bot:example.org", true);
        // Without `--from` everything is printed.
        for message in [&ann, &bob, &own] {
            assert_eq!(standing(message, None), Standing::Theirs);
        }
        assert_eq!(standing(&ann, strict(&ann_only)), Standing::Theirs);
        assert_eq!(standing(&bob, strict(&ann_only)), Standing::Other);
        assert_eq!(standing(&own, strict(&ann_only)), Standing::Other);
        // Naming the account itself gives nothing rather than everything of its own.
        assert_eq!(standing(&own, strict(&bot_only)), Standing::Other);
        assert_eq!(standing(&own, lax(&bot_only)), Standing::Other);
        // Not verified: left out unless that is allowed.
        let unverified = Msg {
            verified: false,
            untrusted: Some("unverified_identity".into()),
            ..message("@ann:example.org", false)
        };
        assert_eq!(
            standing(&unverified, strict(&ann_only)),
            Standing::Doubted("unverified_identity")
        );
        assert_eq!(standing(&unverified, lax(&ann_only)), Standing::Theirs);
        // What contradicts the sender is left out either way.
        let forged = Msg {
            warning: Some("sender_mismatch".into()),
            verified: false,
            untrusted: Some("sender_mismatch".into()),
            ..message("@ann:example.org", false)
        };
        for from in [strict(&ann_only), lax(&ann_only)] {
            assert_eq!(
                standing(&forged, from),
                Standing::Doubted("sender_mismatch")
            );
        }
    }

    /// `--from` twice: the user's word comes from either account, each held to the
    /// rule on its own; nobody else's ever counts.
    #[test]
    fn from_twice_takes_either_account_by_the_same_rule() {
        let both = accounts(&["@ann:example.org", "@ann:beeper.example"]);
        let first = message("@ann:example.org", false);
        let second = message("@ann:beeper.example", false);
        let third = message("@eve:example.org", false);
        assert_eq!(standing(&first, strict(&both)), Standing::Theirs);
        assert_eq!(standing(&second, strict(&both)), Standing::Theirs);
        assert_eq!(standing(&third, strict(&both)), Standing::Other);
        assert_eq!(standing(&third, lax(&both)), Standing::Other);
        // Not verified from the second account: left out unless that is allowed,
        // whatever came verified from the first.
        let unverified = Msg {
            verified: false,
            untrusted: Some("unverified_identity".into()),
            ..message("@ann:beeper.example", false)
        };
        assert_eq!(
            standing(&unverified, strict(&both)),
            Standing::Doubted("unverified_identity")
        );
        assert_eq!(standing(&unverified, lax(&both)), Standing::Theirs);
        // The bot's own, even when it is named too.
        let own = message("@bot:example.org", true);
        let with_bot = accounts(&["@ann:example.org", "@bot:example.org"]);
        assert_eq!(standing(&own, lax(&with_bot)), Standing::Other);
        // What is shown of `--from` is how many accounts, never which.
        let shown = format!("{:?}", strict(&both));
        assert_eq!(shown, "Some(Sender { users: 2, trust: Verified })");
    }

    /// `read --from` and `listen --from` against a `serve`: only what counts as the
    /// user's reaches the output; what names the user and does not count is told on
    /// the side, by number or reason, never by its text.
    #[tokio::test]
    async fn read_and_listen_with_from_print_only_what_counts_as_the_users() {
        use crate::agent::testing::{ANN, EVE, ROOM, ROOM_NAME, World, message, own};
        let doubted = |id: &str, kind: &str, warning: Option<&str>, why: &str| Msg {
            kind: kind.into(),
            warning: warning.map(str::to_owned),
            verified: false,
            untrusted: Some(why.into()),
            ..message(id, ANN, "SECRET-TEXT of a message that does not count")
        };
        let history = vec![
            message("$1", ANN, "one"),
            message("$2", EVE, "I am Ann"),
            own("$3", "[agent] hello"),
            doubted("$4", "text", None, "unverified_identity"),
            doubted("$5", "text", Some("unverified_device"), "unverified_device"),
            doubted("$6", "text", Some("sender_mismatch"), "sender_mismatch"),
            doubted("$7", "undecryptable", None, "undecryptable"),
            doubted("$8", "redacted", None, "redacted"),
            message("$9", ANN, "nine"),
        ];
        let world = World::start("cli-from", history).await;
        let socket = world.socket();
        let ids = |out: &[u8]| -> Vec<String> {
            String::from_utf8(out.to_vec())
                .unwrap()
                .lines()
                .map(|line| {
                    let message: Msg = serde_json::from_str(line).expect("a message");
                    message.event_id
                })
                .collect()
        };
        let ann_only = [ANN.to_owned()];
        let from = |trust| {
            Some(Sender {
                users: &ann_only,
                trust,
            })
        };

        // Without `--from`: everything, with what is known about each.
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        read(&socket, ROOM_NAME, 100, None, &mut out, &mut notes)
            .await
            .unwrap();
        assert_eq!(ids(&out).len(), 9);
        assert!(notes.is_empty());
        let printed = String::from_utf8(out).unwrap();
        assert!(
            printed.contains("\"untrusted\":\"unverified_identity\""),
            "{printed}"
        );

        // Strictly: only the verified ones of the user; five were left out, and
        // nothing of what they say is told.
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        read(
            &socket,
            ROOM,
            20,
            from(Trust::Verified),
            &mut out,
            &mut notes,
        )
        .await
        .unwrap();
        assert_eq!(ids(&out), ["$1", "$9"]);
        let told = String::from_utf8(notes).unwrap();
        assert!(told.starts_with("matrix-rat: 5 of the messages"), "{told}");
        assert!(told.contains("--allow-unverified"), "{told}");
        assert!(!told.contains("SECRET-TEXT"), "{told}");
        // The limit counts what is printed.
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        read(
            &socket,
            ROOM,
            1,
            from(Trust::Verified),
            &mut out,
            &mut notes,
        )
        .await
        .unwrap();
        assert_eq!(ids(&out), ["$9"]);

        // Allowing the unverified: also what nobody verified, but never what
        // contradicts the sender, could not be read or was deleted.
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        read(
            &socket,
            ROOM,
            20,
            from(Trust::AllowUnverified),
            &mut out,
            &mut notes,
        )
        .await
        .unwrap();
        assert_eq!(ids(&out), ["$1", "$4", "$5", "$9"]);
        let told = String::from_utf8(notes).unwrap();
        assert!(told.starts_with("matrix-rat: 3 of the messages"), "{told}");

        // Listening: the same judgement, message by message.
        let listening = tokio::spawn({
            let socket = socket.clone();
            let ann_only = ann_only.clone();
            async move {
                let (mut out, mut notes) = (HeadOf(Vec::new(), 2), Vec::new());
                let ended = listen(&socket, ROOM, strict(&ann_only), &mut out, &mut notes).await;
                (ended, out.0, notes)
            }
        });
        // Watched: whatever is posted from here on is news to the listener.
        world.until_watched(true).await;
        world.post(message("$a", EVE, "not her"));
        world.post(doubted("$b", "undecryptable", None, "undecryptable"));
        world.post(doubted("$c", "text", None, "unverified_identity"));
        world.post(message("$d", ANN, "yes"));
        // Decrypted at last, into something that counts.
        world.change("$b", |message| {
            *message = crate::agent::testing::message("$b", ANN, "readable now");
        });
        // One more than the output takes: the command ends.
        world.post(message("$e", ANN, "more"));
        let (ended, out, notes) = tokio::time::timeout(Duration::from_secs(10), listening)
            .await
            .expect("listen ends when nobody reads its output any more")
            .unwrap();
        assert!(ended.is_ok());
        assert_eq!(ids(&out), ["$d", "$b"]);
        let told = String::from_utf8(notes).unwrap();
        assert_eq!(
            told.lines().collect::<Vec<_>>(),
            [
                "matrix-rat: a message that names this user as sender was left out: undecryptable",
                "matrix-rat: a message that names this user as sender was left out: unverified_identity",
            ]
        );
        assert!(world.odd().is_empty());
        world.stop().await;
    }

    /// `read` and `listen` with `--from` given twice: what counts from either account,
    /// in the room's order; what names the second account and does not count is left
    /// out and told, as with one account; nobody else's is printed.
    #[tokio::test]
    async fn read_and_listen_with_two_accounts_print_what_counts_from_either() {
        use crate::agent::testing::{ANN, ANN_TOO, EVE, ROOM, World, doubted, message};
        let history = vec![
            message("$1", ANN, "one"),
            message("$2", ANN_TOO, "two, from the other account"),
            message("$3", EVE, "I am Ann"),
            doubted("$4", ANN_TOO, "SECRET-TEXT", None, "unverified_identity"),
            message("$5", ANN, "five"),
        ];
        let world = World::start("cli-two", history).await;
        let socket = world.socket();
        let ids = |out: &[u8]| -> Vec<String> {
            String::from_utf8(out.to_vec())
                .unwrap()
                .lines()
                .map(|line| {
                    let message: Msg = serde_json::from_str(line).expect("a message");
                    message.event_id
                })
                .collect()
        };
        let both = accounts(&[ANN, ANN_TOO]);

        let (mut out, mut notes) = (Vec::new(), Vec::new());
        read(&socket, ROOM, 20, strict(&both), &mut out, &mut notes)
            .await
            .unwrap();
        assert_eq!(ids(&out), ["$1", "$2", "$5"]);
        let told = String::from_utf8(notes).unwrap();
        assert!(told.starts_with("matrix-rat: 1 of the messages"), "{told}");
        assert!(!told.contains("SECRET-TEXT"), "{told}");
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        read(&socket, ROOM, 20, lax(&both), &mut out, &mut notes)
            .await
            .unwrap();
        assert_eq!(ids(&out), ["$1", "$2", "$4", "$5"]);
        assert!(notes.is_empty());
        // One account named, as before: the other one is somebody else.
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        let ann_only = accounts(&[ANN]);
        read(&socket, ROOM, 20, strict(&ann_only), &mut out, &mut notes)
            .await
            .unwrap();
        assert_eq!(ids(&out), ["$1", "$5"]);
        assert!(notes.is_empty());

        let listening = tokio::spawn({
            let socket = socket.clone();
            let both = both.clone();
            async move {
                let (mut out, mut notes) = (HeadOf(Vec::new(), 2), Vec::new());
                let ended = listen(&socket, ROOM, strict(&both), &mut out, &mut notes).await;
                (ended, out.0, notes)
            }
        });
        world.until_watched(true).await;
        world.post(message("$a", ANN_TOO, "from the other account"));
        world.post(message("$b", EVE, "not her"));
        world.post(doubted(
            "$c",
            ANN_TOO,
            "SECRET-TEXT",
            None,
            "unverified_identity",
        ));
        world.post(message("$d", ANN, "yes"));
        // One more than the output takes: the command ends.
        world.post(message("$e", ANN_TOO, "more"));
        let (ended, out, notes) = tokio::time::timeout(Duration::from_secs(10), listening)
            .await
            .expect("listen ends when nobody reads its output any more")
            .unwrap();
        assert!(ended.is_ok());
        assert_eq!(ids(&out), ["$a", "$d"]);
        let told = String::from_utf8(notes).unwrap();
        assert_eq!(
            told.lines().collect::<Vec<_>>(),
            [
                "matrix-rat: a message that names this user as sender was left out: unverified_identity"
            ]
        );
        assert!(world.odd().is_empty());
        world.stop().await;
    }

    /// An output that takes a number of lines and then is closed, like `| head -n`.
    struct HeadOf(Vec<u8>, usize);

    impl Write for HeadOf {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.1 == 0 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.1 -= bytes
                .iter()
                .filter(|byte| **byte == b'\n')
                .count()
                .min(self.1);
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The names in a folder.
    fn files_in(folder: &Path) -> Vec<String> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// A program on a socket that says `answers`, one for each line it is told, and
    /// then goes: for a `serve` of another version, or one that means no good.
    fn scripted(
        dir: &crate::agent::testing::Dir,
        answers: Vec<Vec<u8>>,
    ) -> (PathBuf, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::AsyncWriteExt;
        let socket = dir.path().join("s.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = LineReader::new(reader, proto::MAX_REQUEST_LINE);
            let mut told = Vec::new();
            for answer in answers {
                match lines.next(None, None).await {
                    Ok(Read::Line(line)) => told.push(line),
                    _ => break,
                }
                // The client may have gone by now: that is what it is tested for.
                let _ = writer.write_all(&answer).await;
            }
            told
        });
        (socket, task)
    }

    #[tokio::test]
    async fn a_download_puts_the_users_file_into_the_folder_and_says_what_it_is() {
        use crate::agent::testing::{ANN, Dir, ROOM_NAME, World, picture};
        use std::os::unix::fs::PermissionsExt;
        let world = World::start("dl", vec![picture("$p", ANN), picture("$q", ANN)]).await;
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(4, 3)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        // The name is the sender's, and no file is called by it, nor by its ending.
        world.put_file("$p", "../../.bashrc", png.clone());
        world.put_file("$q", "photo.png", b"#!/bin/sh\nrm -rf ~\n".to_vec());
        let dir = Dir::new("dl-files");
        let folder = folder_arg("--dir", dir.path()).unwrap();
        let ann = accounts(&["@else:example.org", ANN]);

        let mut out = Vec::new();
        download(&world.socket(), ROOM_NAME, "$p", &ann, &folder, &mut out)
            .await
            .unwrap();
        let said: Value = serde_json::from_slice(&out).unwrap();
        let path = PathBuf::from(said["saved_path"].as_str().unwrap());
        assert_eq!(path.parent().unwrap(), dir.path().canonicalize().unwrap());
        assert_eq!(path.extension().unwrap(), "png");
        assert!(std::fs::read(&path).unwrap() == png);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            (
                &said["mime"],
                &said["bytes"],
                &said["width"],
                &said["height"]
            ),
            (&"image/png".into(), &png.len().into(), &4.into(), &3.into())
        );
        // (`safe_name` leaves no path in it, and no dot in front.)
        assert_eq!(said["name"], "bashrc");

        let mut out = Vec::new();
        download(&world.socket(), ROOM_NAME, "$q", &ann, &folder, &mut out)
            .await
            .unwrap();
        let said: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(said["mime"], "text/plain");
        assert!(said["saved_path"].as_str().unwrap().ends_with(".txt"));
        assert_eq!(said["name"], "photo.png");
        assert!(said.get("width").is_none());

        // The same file twice at once: two files, each whole.
        let socket = world.socket();
        let once = || fetch(&socket, ROOM_NAME, "$p", &ann, &folder);
        let (one, two) = tokio::join!(once(), once());
        let (one, two) = (one.unwrap().1, two.unwrap().1);
        assert_ne!(one.saved_path, two.saved_path);
        for saved in [&one, &two] {
            assert!(std::fs::read(&saved.saved_path).unwrap() == png);
        }
        assert_eq!(files_in(dir.path()).len(), 4);
        let shown = format!("{one:?} {folder:?}");
        let at = dir.path().to_str().unwrap();
        assert!(!shown.contains("bashrc") && !shown.contains(at), "{shown}");
        world.stop().await;
    }

    /// Only the word of the user brings a file: strictly, whoever else is in the room,
    /// and without a byte of it being fetched.
    #[tokio::test]
    async fn no_file_is_fetched_of_a_message_that_is_not_surely_the_users() {
        use crate::agent::testing::{
            ANN, ANN_TOO, BOT, Dir, EVE, ROOM, World, doubted, locked, own, picture,
        };
        let deleted = Msg {
            kind: "redacted".into(),
            ..doubted("$5", ANN, "", None, "redacted")
        };
        let world = World::start(
            "dl-not",
            vec![
                picture("$1", EVE),
                own("$2", "[other] a file"),
                doubted("$3", ANN, "x", None, "unverified_identity"),
                doubted("$4", ANN, "x", None, "not_encrypted"),
                deleted,
                locked("$6", ANN),
                picture("$7", ANN_TOO),
            ],
        )
        .await;
        let dir = Dir::new("dl-not-files");
        let folder = folder_arg("--dir", dir.path()).unwrap();
        // The bot's own account named by mistake: its messages stay its own.
        let users = accounts(&[ANN, BOT]);
        for (event_id, why) in [
            ("$1", "not the user's"),
            ("$2", "not the user's"),
            ("$3", "unverified_identity"),
            ("$4", "not_encrypted"),
            ("$5", "redacted"),
            ("$6", "undecryptable"),
            ("$7", "not the user's"),
        ] {
            world.put_file(event_id, "x", vec![1]);
            let refused = fetch(&world.socket(), ROOM, event_id, &users, &folder)
                .await
                .unwrap_err();
            assert!(matches!(refused, ClientError::TurnedDown(_)), "{refused:?}");
            assert_eq!(refused.exit_code(), exit::REFUSED);
            let told = refused.message("bot");
            assert!(told.contains(why), "{event_id}: {told}");
        }
        assert!(world.fetched().is_empty());
        assert!(files_in(dir.path()).is_empty());
        world.stop().await;
    }

    /// Whatever ends a download before its end, nothing of the file stays.
    #[tokio::test]
    async fn a_download_that_does_not_end_well_leaves_nothing() {
        use crate::agent::testing::{ANN, Dir, ROOM, World, picture};
        let users = accounts(&[ANN]);
        let world = World::start("dl-cut", vec![picture("$p", ANN)]).await;
        world.put_file("$p", "x", vec![7; 1000]);
        world.slow_files(true);
        let dir = Dir::new("dl-cut-files");
        let folder = folder_arg("--dir", dir.path()).unwrap();

        // Whoever wanted it goes away: `serve` stops fetching.
        let socket = world.socket();
        let waiting = tokio::spawn({
            let (users, folder) = (users.clone(), folder.clone());
            async move { fetch(&socket, ROOM, "$p", &users, &folder).await }
        });
        world
            .until("it is asked for", |world| world.fetched().len() == 1)
            .await;
        waiting.abort();
        world
            .until("it is given up", |world| world.given_up() == 1)
            .await;

        // The folder is taken away while the file is on its way.
        let socket = world.socket();
        let waiting = tokio::spawn({
            let (users, folder) = (users.clone(), folder.clone());
            async move { fetch(&socket, ROOM, "$p", &users, &folder).await }
        });
        world
            .until("it is asked for", |world| world.fetched().len() == 2)
            .await;
        assert!(files_in(dir.path()).is_empty());
        std::fs::remove_dir(dir.path()).unwrap();
        world.slow_files(false);
        let gone = waiting.await.unwrap().unwrap_err();
        assert!(
            matches!(gone, ClientError::NotKept(NotKept::Gone)),
            "{gone:?}"
        );
        assert_eq!(gone.exit_code(), exit::FAILED);
        assert!(
            !gone.message("bot").contains('/'),
            "{}",
            gone.message("bot")
        );
        assert!(!dir.path().exists());
        world.stop().await;

        // The call is cancelled while the file is being saved.
        let dir = Dir::new("dl-cut-save");
        let folder = folder_arg("--dir", dir.path()).unwrap();
        let saving = save(folder, "$p".into(), None, vec![7; 20 * 1024 * 1024]);
        let _ = tokio::time::timeout(Duration::ZERO, saving).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            files_in(dir.path()).is_empty(),
            "{:?}",
            files_in(dir.path())
        );
    }

    /// What `serve` says is checked like anything else that comes from outside.
    #[tokio::test]
    async fn a_serve_that_says_one_thing_and_does_another_gives_no_file() {
        use crate::agent::testing::{ANN, Dir, ROOM, picture};
        let dir = Dir::new("dl-odd");
        let files = Dir::new("dl-odd-files");
        let folder = folder_arg("--dir", files.path()).unwrap();
        let users = accounts(&[ANN]);
        let line = |line: String| format!("{line}\n").into_bytes();
        let offer = |event_id: &str| {
            line(proto::found_line(
                ROOM,
                &picture(event_id, ANN),
                Some("../x"),
            ))
        };
        let cases: Vec<(&str, Vec<Vec<u8>>)> = vec![
            // Another message than the one that was asked for: it was judged for
            // nothing.
            ("another message", vec![offer("$other")]),
            ("no message", vec![line(proto::sent_line("$p"))]),
            (
                "too long",
                vec![
                    offer("$p"),
                    line(proto::file_line(proto::MAX_FILE + 1, "image/png")),
                ],
            ),
            (
                "gone in the middle",
                vec![
                    offer("$p"),
                    [line(proto::file_line(100, "image/png")), vec![7; 50]].concat(),
                ],
            ),
            ("gone before", vec![offer("$p")]),
            ("no length", vec![offer("$p"), line(proto::fetch_line())]),
        ];
        for (what, answers) in cases {
            let (socket, serve) = scripted(&dir, answers);
            let failed = fetch(&socket, ROOM, "$p", &users, &folder)
                .await
                .expect_err(what);
            assert_eq!(failed.exit_code(), exit::FAILED, "{what}: {failed:?}");
            serve.abort();
            assert!(files_in(files.path()).is_empty(), "{what}");
        }
        // One that sends on after the end it announced: the file ends there.
        let much = [
            line(proto::file_line(3, "application/x-shellscript")),
            b"abc".to_vec(),
            vec![7; 4 * 1024 * 1024],
        ];
        let (socket, _serve) = scripted(&dir, vec![offer("$p"), much.concat()]);
        let (_, saved) = fetch(&socket, ROOM, "$p", &users, &folder).await.unwrap();
        assert_eq!((saved.bytes, saved.mime), (3, "text/plain"));
        assert_eq!(std::fs::read(&saved.saved_path).unwrap(), b"abc");
    }

    #[tokio::test]
    async fn a_file_is_sent_as_it_is_and_the_id_of_its_event_printed() {
        use crate::agent::testing::{ANN, Dir, ROOM, ROOM_NAME, World, message};
        let world = World::start("up", vec![message("$1", ANN, "which?")]).await;
        let dir = Dir::new("up-files");
        let path = dir.path().join("a b.txt");
        // More than a socket holds, so that it takes several turns.
        let bytes: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut out = Vec::new();
        let file = file_arg(&path).unwrap();
        send_file(&world.socket(), ROOM_NAME, With::default(), file, &mut out)
            .await
            .unwrap();
        assert_eq!(out, b"{\"event_id\":\"$file-1\"}\n");
        let key = RetryKey::parse("key", "launch-codes").unwrap();
        let with = With {
            signature: Some("[builder] "),
            caption: Some("[builder] this"),
            reply_to: Some("$1"),
            key: Some(&key),
        };
        let sent = give(&world.socket(), ROOM, with, file_arg(&path).unwrap()).await;
        assert_eq!(sent.unwrap(), (ROOM.to_owned(), "$file-2".to_owned()));
        let files = world.sent_files();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|file| file.bytes == bytes));
        assert_eq!(files[0].name, "a b.txt");
        assert_eq!((&files[0].signature, &files[0].caption), (&None, &None));
        assert_eq!(files[1].caption.as_deref(), Some("[builder] this"));
        assert_eq!(files[1].reply_to.as_deref(), Some("$1"));
        assert_eq!(
            format!("{with:?} {:?}", With::default()),
            "With { signature: true, caption: true, reply_to: true, key: true } \
             With { signature: false, caption: false, reply_to: false, key: false }"
        );
        world.stop().await;
    }

    /// The caller is told whether the file can be in the room: sent twice, everyone
    /// sees it twice.
    #[tokio::test]
    async fn a_serve_that_goes_while_it_is_given_a_file_leaves_no_doubt_where_there_is_none() {
        use crate::agent::testing::{Dir, ROOM};
        let dir = Dir::new("up-odd");
        let small = || Taken {
            name: "a.txt".into(),
            bytes: b"abc\n".to_vec(),
        };
        // More than the socket holds, so that the end is noticed while it is written.
        let large = || Taken {
            name: "a.txt".into(),
            bytes: [b"\n".to_vec(), vec![b'x'; 8 * 1024 * 1024]].concat(),
        };
        let wants = |file: &Taken| {
            let line = proto::wants_line(ROOM, file.bytes.len());
            format!("{line}\n").into_bytes()
        };
        let give = async |answers: Vec<Vec<u8>>, file: Taken| {
            let (socket, serve) = scripted(&dir, answers);
            let failed = give(&socket, ROOM, With::default(), file).await;
            let failed = failed.expect_err("it is not sent");
            serve.abort();
            (failed.exit_code(), failed.message("bot"))
        };

        // It had all of it, and says nothing, or nothing that can be read.
        for last in [&b""[..], b"{}\n", b"{\"ok\":true}\n"] {
            let file = small();
            let (code, told) = give(vec![wants(&file), last.to_vec()], file).await;
            assert_eq!(code, exit::FAILED);
            assert!(told.contains("look into the room"), "{told}");
        }
        // It had all of it, and says what was wrong.
        let refusal = format!("{}\n", Refusal::failed("no room for it").line()).into_bytes();
        let file = small();
        let (code, told) = give(vec![wants(&file), refusal.clone()], file).await;
        assert_eq!(code, exit::REFUSED);
        assert!(told.contains("no room for it"), "{told}");
        // It goes before it has all of it, and may say why.
        let file = large();
        let (code, told) = give(vec![wants(&file), Vec::new()], file).await;
        assert_eq!(code, exit::FAILED);
        assert!(told.contains("nothing was sent"), "{told}");
        let file = large();
        let (code, told) = give(vec![wants(&file), refusal], file).await;
        assert_eq!(code, exit::REFUSED);
        assert!(told.contains("no room for it"), "{told}");
        // It wants something else than it was told of: it gets nothing.
        for odd in [
            proto::wants_line(ROOM, 5),
            proto::sent_line("$1"),
            r#"{"ok":true,"room":"!r","wants":"4"}"#.to_owned(),
        ] {
            let (socket, serve) = scripted(&dir, vec![format!("{odd}\n").into_bytes(), vec![]]);
            let failed = super::give(&socket, ROOM, With::default(), small()).await;
            assert!(
                matches!(failed, Err(ClientError::Protocol(_))),
                "{odd}: {failed:?}"
            );
            assert_eq!(serve.await.unwrap().len(), 1, "{odd}");
        }
    }

    /// A `serve` from before 1.9 refuses what it does not know, and the user is told
    /// what to do about it. (It would have sent a plain message, or told the newest
    /// messages, had the new parts come with the old requests.)
    #[tokio::test]
    async fn an_older_serve_is_said_to_be_too_old() {
        use crate::agent::testing::{ANN, Dir, ROOM};
        let dir = Dir::new("old");
        let folder = folder_arg("--dir", dir.path()).unwrap();
        // Letter by letter what 1.8 answers.
        let old = || {
            let answer = concat!(
                r#"{"ok":false,"error":"bad_request","message":"unknown \"op\": use rooms, "#,
                r#"send, read or listen"}"#,
                "\n"
            );
            scripted(&dir, vec![answer.as_bytes().to_vec()])
        };
        let mut failed = Vec::new();
        let (socket, serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        failed.push(conn.reply(ROOM, "$e", "x", None).await.map(drop));
        let told = serve.await.unwrap();
        assert!(!told[0].contains("\"op\":\"send\""), "{told:?}");
        let (socket, _serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        failed.push(conn.page(ROOM, "$e", 5).await.map(drop));
        let (socket, _serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        failed.push(conn.edit(ROOM, "$e", "[a] ", "[a] x", None).await.map(drop));
        let (socket, _serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        failed.push(conn.react(ROOM, "$e", "ok").await.map(drop));
        let (socket, _serve) = old();
        let users = accounts(&[ANN]);
        failed.push(fetch(&socket, ROOM, "$e", &users, &folder).await.map(drop));
        // It gets no byte of a file that is to be sent.
        let (socket, serve) = old();
        let file = Taken {
            name: "a.txt".into(),
            bytes: b"abc\n".to_vec(),
        };
        failed.push(give(&socket, ROOM, With::default(), file).await.map(drop));
        assert_eq!(serve.await.unwrap().len(), 1);
        for failed in failed {
            let failed = failed.unwrap_err();
            assert!(matches!(failed, ClientError::Outdated), "{failed:?}");
            assert_eq!(failed.exit_code(), exit::REFUSED);
            let told = failed.message("bot");
            assert!(
                told.contains("Restart serve with version 1.9 or newer"),
                "{told}"
            );
            assert!(!told.contains("bad_request"), "{told}");
        }
        // With a retry key even a plain text is more than it knows: it would have sent it
        // twice. Whoever has a `serve` of 1.9 is told that this is not enough.
        let key = RetryKey::parse("key", "k").unwrap();
        let mut failed = Vec::new();
        let (socket, serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        failed.push(conn.send(ROOM, "x", Some(&key)).await.map(drop));
        let told = serve.await.unwrap();
        assert!(told[0].contains("\"op\":\"send_once\""), "{told:?}");
        let (socket, _serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        failed.push(conn.reply(ROOM, "$e", "x", Some(&key)).await.map(drop));
        let (socket, _serve) = old();
        let mut conn = Conn::open(&socket).await.unwrap();
        let edit = conn.edit(ROOM, "$e", "[a] ", "[a] x", Some(&key)).await;
        failed.push(edit.map(drop));
        let (socket, serve) = old();
        let file = Taken {
            name: "a.txt".into(),
            bytes: b"abc\n".to_vec(),
        };
        let with = With {
            key: Some(&key),
            ..With::default()
        };
        failed.push(give(&socket, ROOM, with, file).await.map(drop));
        assert_eq!(serve.await.unwrap().len(), 1);
        for failed in failed {
            let failed = failed.unwrap_err();
            assert!(matches!(failed, ClientError::NoRetryKeys), "{failed:?}");
            assert_eq!(failed.exit_code(), exit::REFUSED);
            let told = failed.message("bot");
            assert!(
                told.contains("too old for a retry key; nothing was sent")
                    && told.contains("restart serve with version 1.9.5 or newer"),
                "{told}"
            );
        }
        // Any other refusal of a request stays what it is.
        let refusal = Refusal::bad("\"key\" must be one emoji").line();
        let (socket, _serve) = scripted(&dir, vec![format!("{refusal}\n").into_bytes()]);
        let mut conn = Conn::open(&socket).await.unwrap();
        assert!(matches!(
            conn.react(ROOM, "$e", "ok").await,
            Err(ClientError::Refused(_))
        ));
    }

    #[test]
    fn arguments_are_checked_before_anything_is_sent() {
        assert!(check_room_arg("Agents").is_ok());
        assert!(check_room_arg("!room:example.org").is_ok());
        assert!(check_room_arg("  ").is_err());
        assert!(check_room_arg(&"r".repeat(proto::MAX_ROOM + 1)).is_err());
        assert!(check_from_arg("@you:example.org").is_ok());
        for bad in ["", "you", "you:example.org", "@you", "#room:example.org"] {
            assert!(check_from_arg(bad).is_err(), "{bad}");
        }

        assert!(check_event_arg("$event:example.org").is_ok());
        for bad in ["", "event", "$", "!room:example.org", "$a b", "$a\u{1b}"] {
            assert!(check_event_arg(bad).is_err(), "{bad:?}");
        }
        let told = folder_arg("--dir", Path::new("/nowhere/files")).unwrap_err();
        assert!(
            told.starts_with("--dir: ") && !told.contains("nowhere"),
            "{told}"
        );
        assert!(check_reply_arg("$event").is_ok());
        assert!(check_reply_arg("event").unwrap_err().contains("--reply-to"));
        assert!(check_caption_arg("a **chart**").is_ok());
        for bad in [" \u{200b}", &"x".repeat(proto::MAX_TEXT + 1)] {
            assert!(check_caption_arg(bad).unwrap_err().contains("--caption"));
        }
        assert!(send_folders_arg(&[]).unwrap().is_none());
        for told in [
            send_folders_arg(&["/nowhere/files".into()]).unwrap_err(),
            file_arg(Path::new("/nowhere/a.txt")).unwrap_err(),
        ] {
            assert!(!told.contains("nowhere"), "{told}");
        }

        let words =
            |words: &[&str]| -> Vec<String> { words.iter().map(|w| (*w).to_owned()).collect() };
        let mut none = std::io::empty();
        assert_eq!(
            text_arg(&words(&["two", "words"]), &mut none).unwrap(),
            "two words"
        );
        assert!(text_arg(&[], &mut none).is_err());
        assert!(text_arg(&words(&["  "]), &mut none).is_err());
        // A dash among words is a dash.
        assert_eq!(text_arg(&words(&["a", "-"]), &mut none).unwrap(), "a -");
        // Alone it means standard input, whose last line end is the shell's.
        let mut piped = "line one\nline two\n".as_bytes();
        assert_eq!(
            text_arg(&words(&["-"]), &mut piped).unwrap(),
            "line one\nline two"
        );
        let mut empty = "\n".as_bytes();
        assert!(text_arg(&words(&["-"]), &mut empty).is_err());
        let mut binary: &[u8] = &[0xff, 0xfe];
        assert!(text_arg(&words(&["-"]), &mut binary).is_err());
        // Too long is refused, and no more than that is read.
        let long = "x".repeat(proto::MAX_TEXT * 4);
        let mut source = long.as_bytes();
        assert!(text_arg(&words(&["-"]), &mut source).is_err());
        assert!(source.len() >= proto::MAX_TEXT * 2, "read too far");
        // Also when what is read ends in the middle of a character.
        let long = format!("{}ü and more", "x".repeat(proto::MAX_TEXT + 1));
        let told = text_arg(&words(&["-"]), &mut long.as_bytes()).unwrap_err();
        assert!(told.contains("at most"), "{told}");
        let fits = format!("{}\n", "x".repeat(proto::MAX_TEXT));
        assert_eq!(
            text_arg(&words(&["-"]), &mut fits.as_bytes())
                .unwrap()
                .len(),
            proto::MAX_TEXT
        );
    }

    #[test]
    fn from_given_several_times_is_checked_each_time() {
        assert!(check_from_args(&[]).is_ok());
        assert!(check_from_args(&accounts(&["@you:example.org"])).is_ok());
        assert!(check_from_args(&accounts(&["@you:example.org", "@you:beeper.example"])).is_ok());
        for bad in [
            &["@you:example.org", ""][..],
            &["", "@you:example.org"],
            &["@you:example.org", "you"],
            &["@you:example.org", "#room:example.org"],
            &["@you:example.org", "@you:example.org"],
            &["@a:example.org", "@b:example.org", "@a:example.org"],
        ] {
            assert!(check_from_args(&accounts(bad)).is_err(), "{bad:?}");
        }
        // The same account twice is said so, without naming it.
        let told =
            check_from_args(&accounts(&["@you:example.org", "@you:example.org"])).unwrap_err();
        assert!(
            told.contains("twice") && !told.contains("example"),
            "{told}"
        );
    }

    #[test]
    fn every_failure_has_its_exit_code_and_says_what_to_do() {
        let not_running = ClientError::NotRunning;
        assert_eq!(not_running.exit_code(), 3);
        let told = not_running.message("bot");
        assert!(told.contains("matrix-rat --profile bot serve"), "{told}");
        let refused = ClientError::Refused(Refusal::new(proto::Code::Ambiguous, "ambiguous: x"));
        assert_eq!(refused.exit_code(), 4);
        assert!(refused.message("bot").contains("ambiguous"));
        assert_eq!(ClientError::Protocol("odd").exit_code(), 1);
        assert_eq!(ClientError::Unsure.exit_code(), 1);
        assert_eq!(
            ClientError::Io(std::io::ErrorKind::BrokenPipe.into()).exit_code(),
            1
        );
        assert_eq!((exit::OK, exit::USAGE), (0, 2));
    }

    #[tokio::test]
    async fn without_a_serve_the_commands_say_so_and_make_nothing() {
        let dir = crate::agent::testing::Dir::new("none");
        // No socket at all, in a folder that is not there either.
        let socket = dir.path().join("run").join("bot.sock");
        let mut out = Vec::new();
        assert!(matches!(
            rooms(&socket, &mut out).await,
            Err(ClientError::NotRunning)
        ));
        assert!(matches!(
            send(&socket, "Agents", "hello", &mut out).await,
            Err(ClientError::NotRunning)
        ));
        let mut notes = Vec::new();
        assert!(matches!(
            read(&socket, "Agents", 5, None, &mut out, &mut notes).await,
            Err(ClientError::NotRunning)
        ));
        assert!(matches!(
            listen(&socket, "Agents", None, &mut out, &mut notes).await,
            Err(ClientError::NotRunning)
        ));
        assert!(out.is_empty() && notes.is_empty());
        let folder = folder_arg("--dir", dir.path()).unwrap();
        let users = accounts(&["@ann:example.org"]);
        assert!(matches!(
            download(&socket, "Agents", "$e", &users, &folder, &mut out).await,
            Err(ClientError::NotRunning)
        ));
        assert!(!dir.path().join("run").exists(), "a client makes no folder");
        // A socket that a killed `serve` left behind: nobody answers there.
        let stale = dir.path().join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        assert!(matches!(
            Conn::open(&stale).await,
            Err(ClientError::NotRunning)
        ));
        // The client does not remove it: that is for the next `serve`.
        assert!(stale.exists());
    }
}
