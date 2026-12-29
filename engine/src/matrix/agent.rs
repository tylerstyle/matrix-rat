//! The worker's side of the agent channel (`matrix-rat serve`): sending a text,
//! reading the latest messages of a room, and watching rooms for news. What is done
//! with one message that the caller names (its file, an edit, a reaction, the messages
//! before it) is in [`single`], and sending a file in [`upload`].
//!
//! It keeps apart from [`super::rooms::Timelines`], which serves the one room the app
//! has open: every read and every watched room gets a timeline of its own from the
//! SDK, on the same event cache and the same sync. Such a timeline is only looked at.
//! Nothing here sends a read receipt, moves the read marker, takes back a "marked as
//! unread" or says that someone is typing, so a room read through here stays unread
//! for the account. (A message that is *sent* counts as read up to itself on the
//! server; that is how Matrix counts, and no receipt of ours.) Nothing here joins,
//! leaves or creates a room either: a room the account is not in is refused.
//!
//! Each request runs in a task of its own with a time limit, and the number of
//! watched rooms and of running requests is bounded.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures::{Stream, StreamExt, pin_mut};
use matrix_sdk::deserialized_responses::{DeviceLinkProblem, VerificationLevel, VerificationState};
use matrix_sdk::ruma::events::room::message::{MessageType, RoomMessageEventContent};
use matrix_sdk::ruma::{EventId, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::{
    MsgLikeKind, RoomExt, Timeline, TimelineFocus, TimelineItem, TimelineItemContent,
};
use tokio::sync::watch;

mod number;
mod single;
mod upload;

pub use single::{Found, HeldFile};
pub use upload::FileToSend;

use super::MatrixEvent;
use super::convert::Repeats;
use super::direct::{Blocked, Door, GivenUp, PATIENCE};
use super::paging::{self, PageError};
use super::safety::IgnoredSet;
use crate::agent::proto::{self, Msg, Page};
use crate::agent::retry::RetryKey;
use crate::logsafe;
use crate::model::Shield;
use crate::picture_metadata::Metadata;
use crate::rt::{self, AbortHandle, JoinHandle, JoinSet};
use crate::time::Instant;

/// The newest messages of a watched room that are told on every change.
pub const WATCH_TAIL: usize = 100;
/// How far a watch goes back for a first message of a room that shows none, and for
/// how long (well within the time a `listen` waits to be let in).
const WATCH_LOAD_PAGES: usize = 3;
const WATCH_LOAD_BUDGET: Duration = Duration::from_secs(10);
/// How many of a timeline's newest items are looked at for its newest messages. They
/// are among them unless nearly all of the room's last items are something else (who
/// joined, what was set, the days); what a long timeline holds before them is not
/// looked at, so a look costs the same on a watch's first day and after weeks.
const SCAN: usize = 10 * WATCH_TAIL;
/// How much of a room's timeline a watch keeps: a live timeline holds all that comes
/// while it is open, and `serve` runs for weeks.
#[derive(Clone, Copy)]
struct Keep {
    /// Once the timeline holds more items than this (and more than twice what it held
    /// when it was opened), it is let go of and opened anew.
    items: usize,
    /// How long the room is not followed in between: the SDK trims what it keeps of
    /// a room to its newest part once nothing follows the room.
    pause: Duration,
}
const WATCH_KEEP: Keep = Keep {
    items: 2 * SCAN,
    pause: Duration::from_secs(1),
};
/// Rooms watched at once.
pub const MAX_WATCHED: usize = 16;
/// Sends and reads running at once.
const MAX_TASKS: usize = 64;
/// How long the server may take to accept a message.
const SEND_TIMEOUT: Duration = Duration::from_secs(60);
/// How long opening a room's messages may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// Events asked for at a time when a read needs older messages.
const PAGE: u16 = 40;
/// How often a read asks for older messages at most, how long one such request may
/// take, and how long all of them together.
const READ_PAGES: usize = 8;
const PAGE_TIMEOUT: Duration = Duration::from_secs(20);
const READ_BUDGET: Duration = Duration::from_secs(60);
/// How long a read waits for the messages it asked for to show in the timeline.
const SETTLE: Duration = Duration::from_secs(2);

// ----- what `serve` sees ----------------------------------------------------------------

/// What `serve` asks for. A `key`: the client may ask for the same again, and it is to be
/// in the room once ([`number`]).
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
    pub(super) fn shown(&self, ids: bool) -> String {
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
    /// The newest messages of a watched room (at most [`WATCH_TAIL`]), oldest first:
    /// sent once when the watch begins and again whenever its timeline changes.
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
    /// [`proto::MAX_FILE`] bytes.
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
    pub(super) fn shown(&self, full: bool) -> String {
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

// ----- the worker side ------------------------------------------------------------------

/// Lives as long as a session.
pub struct Agent {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: super::left::LeftRooms,
    /// Asked right before something is sent.
    door: Door,
    /// What becomes of the metadata of pictures ([`super::WorkerOptions::metadata`]).
    metadata: Metadata,
    /// By room id: the task that tells a watched room's news.
    watchers: HashMap<String, JoinHandle<()>>,
    /// Sends, reads and all else that is running.
    tasks: JoinSet<()>,
    /// By request: how to stop looking for a file, fetching one, or sending one.
    files: HashMap<u64, AbortHandle>,
}

impl Agent {
    pub fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: super::left::LeftRooms,
        metadata: Metadata,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            left,
            door: Default::default(),
            metadata,
            watchers: HashMap::new(),
            tasks: JoinSet::new(),
            files: HashMap::new(),
        }
    }

    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    /// Starts what `command` asks for and returns at once.
    pub fn handle(&mut self, command: AgentCmd) {
        while self.tasks.try_join_next().is_some() {}
        self.watchers.retain(|_, watcher| !watcher.is_finished());
        self.files.retain(|_, task| !task.is_finished());
        match command {
            AgentCmd::Send {
                request,
                room_id,
                text,
                key,
            } => self.send(request, &room_id, text, key),
            AgentCmd::Read {
                request,
                room_id,
                limit,
            } => self.read(request, &room_id, limit),
            AgentCmd::Watch { room_id } => self.watch(room_id),
            AgentCmd::Unwatch { room_id } => {
                if let Some(watcher) = self.watchers.remove(&room_id) {
                    watcher.abort();
                }
            }
            AgentCmd::Reply {
                request,
                room_id,
                event_id,
                text,
                key,
            } => {
                let door = self.door.clone();
                let work = async move |room: Room, _| {
                    single::reply(&door, &room, &event_id, &text, key.as_ref()).await
                };
                self.run(request, &room_id, "answer", work, |request, result| {
                    AgentEvent::Sent { request, result }
                });
            }
            AgentCmd::Page {
                request,
                room_id,
                before,
                limit,
            } => {
                let limit = limit.clamp(1, proto::READ_MAX);
                let work = async move |room: Room, ignored: IgnoredSet| {
                    single::page(&room, &before, limit, &ignored).await
                };
                self.run(request, &room_id, "page", work, |request, result| {
                    AgentEvent::Read { request, result }
                });
            }
            AgentCmd::Edit {
                request,
                room_id,
                event_id,
                signature,
                text,
                key,
            } => {
                let door = self.door.clone();
                let work = async move |room: Room, ignored: IgnoredSet| {
                    let (event_id, key) = (&event_id, key.as_ref());
                    single::edit(&door, &room, event_id, &signature, &text, key, &ignored).await
                };
                self.run(request, &room_id, "edit", work, |request, result| {
                    AgentEvent::Sent { request, result }
                });
            }
            AgentCmd::React {
                request,
                room_id,
                event_id,
                key,
            } => {
                let door = self.door.clone();
                let work = async move |room: Room, ignored: IgnoredSet| {
                    single::react(&door, &room, &event_id, &key, &ignored).await
                };
                self.run(request, &room_id, "react", work, |request, result| {
                    AgentEvent::Reacted { request, result }
                });
            }
            AgentCmd::Find {
                request,
                room_id,
                event_id,
            } => {
                let work = async move |room: Room, ignored: IgnoredSet| {
                    single::find(&room, &event_id, &ignored).await
                };
                let task = self.run(request, &room_id, "find", work, |request, result| {
                    AgentEvent::Found {
                        request,
                        result: result.map(Box::new),
                    }
                });
                self.files.extend(task.map(|task| (request, task)));
            }
            AgentCmd::Fetch { request, file } => self.fetch(request, file),
            AgentCmd::Upload {
                request,
                room_id,
                file,
            } => {
                let metadata = self.metadata;
                let door = self.door.clone();
                let work =
                    async move |room: Room, _| upload::send(&door, &room, *file, metadata).await;
                let task = self.run(request, &room_id, "upload", work, |request, result| {
                    AgentEvent::Sent { request, result }
                });
                self.files.extend(task.map(|task| (request, task)));
            }
            AgentCmd::GiveUp { request } => {
                if let Some(task) = self.files.remove(&request) {
                    task.abort();
                }
            }
        }
    }

    pub fn stop(&mut self) {
        self.tasks.abort_all();
        for (_, watcher) in self.watchers.drain() {
            watcher.abort();
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Agent {
    fn emit(&self, event: AgentEvent) {
        let _ = self.events.send(MatrixEvent::Agent(event));
    }

    /// The room a request is for: one the account is in, and nothing else.
    fn room(&self, room_id: &str) -> Result<Room> {
        super::left::joined_room(&self.client, &self.left, room_id)
    }

    /// The room, unless as much is running already as may run at once.
    fn room_for_task(&self, room_id: &str) -> Result<Room> {
        if self.tasks.len() >= MAX_TASKS {
            bail!("too many requests at once");
        }
        self.room(room_id)
    }

    fn send(&mut self, request: u64, room_id: &str, text: String, key: Option<RetryKey>) {
        let room = match self.room_for_task(room_id) {
            Ok(room) => room,
            Err(err) => {
                return self.emit(AgentEvent::Sent {
                    request,
                    result: Err(format!("{err:#}")),
                });
            }
        };
        let events = self.events.clone();
        let door = self.door.clone();
        self.tasks.spawn(async move {
            let result = send_text(&door, &room, &text, key.as_ref()).await;
            if let Err(err) = &result {
                tracing::warn!(why = %logsafe::kind_any(err), "agent: could not send");
            }
            let _ = events.send(MatrixEvent::Agent(AgentEvent::Sent {
                request,
                result: result.map_err(|err| format!("{err:#}")),
            }));
        });
    }

    fn read(&mut self, request: u64, room_id: &str, limit: usize) {
        let room = match self.room_for_task(room_id) {
            Ok(room) => room,
            Err(err) => {
                return self.emit(AgentEvent::Read {
                    request,
                    result: Err(format!("{err:#}")),
                });
            }
        };
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let limit = limit.clamp(1, proto::READ_MAX);
        self.tasks.spawn(async move {
            let result = read_latest(&room, limit, &ignored).await;
            if let Err(err) = &result {
                tracing::warn!(why = %logsafe::kind_any(err), "agent: could not read");
            }
            let _ = events.send(MatrixEvent::Agent(AgentEvent::Read {
                request,
                result: result.map(Page::from).map_err(|err| format!("{err:#}")),
            }));
        });
    }

    /// Runs `work` on the room in a task of its own and tells how it ended as `event`
    /// makes it. `what`: a word for the log. `None`: it did not begin, which is told
    /// already.
    fn run<T, W, F>(
        &mut self,
        request: u64,
        room_id: &str,
        what: &'static str,
        work: W,
        event: fn(u64, Result<T, String>) -> AgentEvent,
    ) -> Option<AbortHandle>
    where
        T: Send + 'static,
        W: FnOnce(Room, IgnoredSet) -> F,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let room = match self.room_for_task(room_id) {
            Ok(room) => room,
            Err(err) => {
                self.emit(event(request, Err(format!("{err:#}"))));
                return None;
            }
        };
        let events = self.events.clone();
        let work = work(room, self.ignored.borrow().clone());
        Some(self.tasks.spawn(async move {
            let result = work.await;
            if let Err(err) = &result {
                tracing::warn!(what, why = %logsafe::kind_any(err), "agent: a request failed");
            }
            let result = result.map_err(|err| format!("{err:#}"));
            let _ = events.send(MatrixEvent::Agent(event(request, result)));
        }))
    }

    fn fetch(&mut self, request: u64, file: HeldFile) {
        if self.tasks.len() >= MAX_TASKS {
            return self.emit(AgentEvent::Fetched {
                request,
                result: Err("too many requests at once".to_owned()),
            });
        }
        let (client, events) = (self.client.clone(), self.events.clone());
        let task = self.tasks.spawn(async move {
            let result = single::fetch(&client, &file).await;
            if let Err(err) = &result {
                tracing::warn!(why = %logsafe::kind_any(err), "agent: could not fetch a file");
            }
            let _ = events.send(MatrixEvent::Agent(AgentEvent::Fetched {
                request,
                result: result.map_err(|err| format!("{err:#}")),
            }));
        });
        self.files.insert(request, task);
    }

    fn watch(&mut self, room_id: String) {
        if self.watchers.contains_key(&room_id) {
            return;
        }
        let room = if self.watchers.len() >= MAX_WATCHED {
            Err(anyhow!("too many rooms are watched at once"))
        } else {
            self.room(&room_id)
        };
        let room = match room {
            Ok(room) => room,
            Err(err) => {
                return self.emit(AgentEvent::WatchEnded {
                    room_id,
                    reason: format!("{err:#}"),
                });
            }
        };
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let watcher = spawn_guarded_watch(
            room_id.clone(),
            events.clone(),
            watch_room(room, room_id.clone(), events, ignored),
        );
        self.watchers.insert(room_id, watcher);
    }
}

/// Spawns `work` for a watched room under `run_or_reply_on_panic` so a panic emits
/// [`AgentEvent::WatchEnded`] instead of starving `listen` / `mcp wait_for_message`
/// forever.
fn spawn_guarded_watch(
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    rt::spawn(async move {
        crate::reply_guard::run_or_reply_on_panic("agent::watch_room", work, move || {
            let _ = events.send(MatrixEvent::Agent(AgentEvent::WatchEnded {
                room_id,
                reason: "watching the room stopped unexpectedly".to_owned(),
            }));
        })
        .await;
    })
}

/// A room's live timeline for looking at: with what was said in threads, and without
/// following the read marker (which nothing here moves).
async fn open(room: &Room) -> Result<Timeline> {
    let build = room
        .timeline_builder()
        .with_internal_id_prefix(super::next_timeline_prefix())
        .with_focus(TimelineFocus::Live {
            // A reply in a thread is an answer like any other.
            hide_threaded_events: false,
        })
        .build();
    rt::timeout(OPEN_TIMEOUT, build)
        .await
        .map_err(|_| anyhow!("opening the room's messages timed out"))?
        .context("could not open the room's messages")
}

/// `text` as the message it is sent as: with the app's own Markdown, and without its
/// slash commands (a text that starts with a slash is a text).
fn content_of(text: &str) -> Result<RoomMessageEventContent> {
    super::rooms::content(&crate::format::message(text))
}

/// Sends `text` and waits for the server to accept it. Not through the send queue:
/// the caller wants to know now, not to have it tried again later.
async fn send_text(door: &Door, room: &Room, text: &str, key: Option<&RetryKey>) -> Result<String> {
    send_content(door, room, content_of(text)?, key).await
}

/// The same for a message that is made already; also with a `key` that its client may come
/// back with.
async fn send_content(
    door: &Door,
    room: &Room,
    content: RoomMessageEventContent,
    key: Option<&RetryKey>,
) -> Result<String> {
    let send = room
        .send(content)
        .with_transaction_id(number::of(room.room_id(), key));
    may_go(door.before_direct(room, PATIENCE).await)?;
    let sent = answer(
        door.send(SEND_TIMEOUT, send.into_future()).await,
        "the message may or may not have been sent",
    )?
    .context("could not send")?;
    Ok(sent.response.event_id.to_string())
}

/// What the client is told if the door lets nothing out: that nothing was sent.
fn may_go(open: Result<(), Blocked>) -> Result<()> {
    open.map_err(|blocked| anyhow!("nothing was sent: {blocked}"))
}

/// What the server answered to something that was sent, or that nobody knows (`unsure`).
fn answer<T>(sent: Result<T, GivenUp>, unsure: &'static str) -> Result<T> {
    sent.map_err(|given_up| match given_up {
        GivenUp::TimedOut => anyhow!("timed out; {unsure}"),
        GivenUp::Fenced => anyhow!("{}; {unsure}", Blocked::Fenced),
    })
}

/// The latest `limit` messages of `room`, oldest first. Older ones are loaded (from
/// the store, then from the server) until there are enough, the room's start is
/// reached, or the budget of requests and of time is used up; what is there by then
/// is the answer.
async fn read_latest(
    room: &Room,
    limit: usize,
    ignored: &watch::Receiver<IgnoredSet>,
) -> Result<Vec<Msg>> {
    let timeline = open(room).await?;
    let own = room.own_user_id().to_owned();
    let (mut items, changes) = timeline.subscribe().await;
    pin_mut!(changes);
    let give_up = Instant::now() + READ_BUDGET;
    let mut pages = 0;
    let mut done = false;
    let mut repeats = Repeats::default();
    loop {
        // What the timeline has worked in meanwhile, without waiting for more.
        while let Some(Some(diffs)) = crate::wakers::next_now(changes.as_mut()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
        let found = messages(&items, &own, &ignored.borrow(), limit, &mut repeats);
        let at_start = items.iter().any(|item| item.is_timeline_start());
        if done || at_start || found.len() >= limit || pages == READ_PAGES {
            return Ok(found);
        }
        pages += 1;
        let limit_at = give_up.min(Instant::now() + PAGE_TIMEOUT);
        match rt::timeout_at(limit_at, paging::backwards(&timeline, PAGE)).await {
            Ok(Ok(reached_start)) => done = reached_start,
            // All caches were cleared after a panic: the next page is of them.
            Ok(Err(PageError::Panicked { cleared: true })) => {}
            Ok(Err(err)) => {
                tracing::debug!(why = %logsafe::kind(&err), "agent: could not load older messages");
                done = true;
            }
            Err(_) => done = true,
        }
        // What was loaded reaches the timeline a moment later.
        if let Ok(Some(diffs)) = rt::timeout(SETTLE, changes.next()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
    }
}

/// Tells the newest messages of `room` now and whenever its timeline changes.
async fn watch_room(
    room: Room,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
) {
    watch_room_keeping(room, room_id, events, ignored, WATCH_KEEP, || {}).await;
}

/// [`watch_room`], keeping `keep` of the room's timeline: one that has grown beyond it
/// is let go of, and after a pause the room is followed in a new one. Nothing is
/// missed meanwhile: the new timeline holds the room's newest messages, and `serve`
/// tells apart what it has told already from what is new. `opening` is called before
/// each timeline is opened.
async fn watch_room_keeping(
    room: Room,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    mut ignored: watch::Receiver<IgnoredSet>,
    keep: Keep,
    mut opening: impl FnMut(),
) {
    let ended = |reason: &str| {
        let _ = events.send(MatrixEvent::Agent(AgentEvent::WatchEnded {
            room_id: room_id.clone(),
            reason: reason.to_owned(),
        }));
    };
    let tell = |messages| {
        events
            .send(MatrixEvent::Agent(AgentEvent::Watched {
                room_id: room_id.clone(),
                messages,
            }))
            .is_ok()
    };
    loop {
        opening();
        match watch_timeline(&room, &mut ignored, keep.items, &tell).await {
            Ok(Followed::Grown) => {}
            Ok(Followed::Ended) => return ended("the room's messages are no longer followed"),
            Ok(Followed::Gone) => return,
            Err(err) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "agent: could not watch a room");
                return ended(&format!("{err:#}"));
            }
        }
        tracing::debug!("agent: a watched room's timeline is opened anew");
        rt::sleep(keep.pause).await;
    }
}

/// Follows `room` in a timeline of its own (see [`follow`]) until it ends, nobody
/// listens, or it holds more than `keep` items. The timeline is let go of on return.
async fn watch_timeline(
    room: &Room,
    ignored: &mut watch::Receiver<IgnoredSet>,
    keep: usize,
    tell: impl FnMut(Vec<Msg>) -> bool,
) -> Result<Followed> {
    let timeline = open(room).await?;
    let own = room.own_user_id().to_owned();
    let (mut items, changes) = timeline.subscribe().await;
    pin_mut!(changes);
    // A room whose messages are not loaded yet looks empty, and what is loaded later
    // would all look new: older ones are loaded first until a message is there (a
    // page may hold none: who joined, what was set), within a few pages and a short
    // time, so that what is told first is what the room holds.
    let give_up = Instant::now() + WATCH_LOAD_BUDGET;
    let mut repeats = Repeats::default();
    for _ in 0..WATCH_LOAD_PAGES {
        while let Some(Some(diffs)) = crate::wakers::next_now(changes.as_mut()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
        if !messages(&items, &own, &ignored.borrow(), 1, &mut repeats).is_empty()
            || items.iter().any(|item| item.is_timeline_start())
        {
            break;
        }
        let page = paging::backwards(&timeline, PAGE);
        let done = match rt::timeout_at(give_up, page).await {
            Ok(Ok(reached_start)) => reached_start,
            // All caches were cleared after a panic: the next page is of them.
            Ok(Err(PageError::Panicked { cleared: true })) => false,
            Ok(Err(err)) => {
                tracing::debug!(why = %logsafe::kind(&err), "agent: could not load a watched room's latest messages");
                break;
            }
            Err(_) => break,
        };
        // What was loaded reaches the timeline a moment later, also when it was
        // all the room has.
        if let Ok(Some(diffs)) = rt::timeout(SETTLE, changes.next()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
        if done {
            break;
        }
    }
    while let Some(Some(diffs)) = crate::wakers::next_now(changes.as_mut()).await {
        for diff in diffs {
            diff.apply(&mut items);
        }
    }
    let keep = kept(keep, items.len());
    Ok(follow(items, changes, &own, ignored, keep, repeats, tell).await)
}

/// How many items a timeline opened with `opened` of them may grow to before it is let
/// go of: `keep`, or twice what it was opened with. A timeline the SDK opens with much
/// of the room in it (while something else follows the room, its cache is not
/// trimmed) is not opened anew at once again.
fn kept(keep: usize, opened: usize) -> usize {
    keep.max(opened.saturating_mul(2))
}

/// How following a watched room's timeline came to an end.
#[derive(Debug, PartialEq, Eq)]
enum Followed {
    /// The timeline's changes ended: the room can no longer be followed.
    Ended,
    /// What is told is no longer taken, or the session is over.
    Gone,
    /// The timeline holds more items than a watch keeps.
    Grown,
}

/// Tells (`tell`) the newest messages among `items` now, and again whenever
/// `changes` or the ignore list change them, until the changes end, what is told is no
/// longer taken, or `items` holds more than `keep` (what is told then is what it held
/// at that point; the changes not taken in go with the timeline). `repeats` is the
/// timeline's.
async fn follow(
    mut items: Vector<Arc<TimelineItem>>,
    changes: impl Stream<Item = Vec<VectorDiff<Arc<TimelineItem>>>> + Unpin,
    own: &UserId,
    ignored: &mut watch::Receiver<IgnoredSet>,
    keep: usize,
    mut repeats: Repeats,
    mut tell: impl FnMut(Vec<Msg>) -> bool,
) -> Followed {
    // A timeline's changes keep a waker on every poll that finds nothing (its skip
    // count, where its window starts, is an eyeball subscriber): a change of the ignore
    // list must not leave them one each time. Polled only when they woke. What remains
    // is one or two for each batch they bring, until the count changes or the timeline
    // goes: a watch takes a new one once this one has grown (`Followed::Grown`).
    let mut changes = crate::wakers::Woken::new(changes);
    // What was told last. Most changes of a timeline change no message as it is
    // handed out (a read receipt, a date divider, an ignored user who said nothing
    // here): those are not told.
    let mut told: Option<Vec<Msg>> = None;
    // The changes ended right after a batch: that is told first.
    let mut ended = false;
    loop {
        let newest = messages(&items, own, &ignored.borrow(), WATCH_TAIL, &mut repeats);
        if told.as_ref() != Some(&newest) {
            if !tell(newest.clone()) {
                return Followed::Gone;
            }
            told = Some(newest);
        }
        if ended {
            return Followed::Ended;
        }
        if items.len() > keep {
            return Followed::Grown;
        }
        tokio::select! {
            diffs = changes.next() => {
                let Some(diffs) = diffs else {
                    return Followed::Ended;
                };
                for diff in diffs {
                    diff.apply(&mut items);
                }
                // What came meanwhile is taken in with it: one look for all of it,
                // up to what a watch keeps.
                while items.len() <= keep {
                    match crate::wakers::next_now(std::pin::Pin::new(&mut changes)).await {
                        Some(Some(diffs)) => {
                            for diff in diffs {
                                diff.apply(&mut items);
                            }
                        }
                        Some(None) => {
                            ended = true;
                            break;
                        }
                        None => break,
                    }
                }
            }
            changed = ignored.changed() => {
                if changed.is_err() {
                    return Followed::Gone;
                }
            }
        }
    }
}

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
            let message = super::convert::event_message(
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
fn strict_doubt(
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
fn message_kind(content: &MessageType) -> &'static str {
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
fn warning(shield: Shield) -> &'static str {
    match shield {
        Shield::UnverifiedDevice => "unverified_device",
        Shield::IdentityChanged => "identity_changed",
        Shield::SenderMismatch => "sender_mismatch",
        Shield::NotEncrypted => "not_encrypted",
        Shield::Unconfirmed => "unconfirmed",
    }
}

#[cfg(test)]
pub(super) mod tests;
