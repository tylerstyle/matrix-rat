//! The worker's side of the agent channel (`matrix-rat serve`): here is the [`Agent`], which
//! starts what `serve` asks for and tells how it ended. What it can be asked, and what it tells,
//! is in [`commands`]; the work itself is by subject:
//!
//! - [`sending`]: a text into a room, and what every way of sending shares. [`upload`]: a file.
//!   [`number`]: what lets a send be repeated without a second message.
//! - [`reading`]: the latest messages of a room. [`watching`]: a room's news, for as long as
//!   somebody listens. [`messages`]: what a client gets to see of the messages of either.
//! - [`single`]: one message that the caller names: its file, an answer, an edit, a reaction, and
//!   the messages before it.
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

use anyhow::{Result, anyhow};
use matrix_sdk::{Client, Room};
use tokio::sync::watch;

use super::MatrixEvent;
use super::direct::Door;
use super::reason::explain_any;
use super::safety::IgnoredSet;
use crate::agent::proto::{self, Page};
use crate::logsafe;
use crate::picture_metadata::Metadata;
use crate::reply_guard::run_or_reply_on_panic;
use crate::rt::{AbortHandle, JoinHandle, JoinSet};

mod commands;
mod messages;
mod number;
mod reading;
mod sending;
mod single;
mod upload;
mod watching;

pub use commands::{AgentCmd, AgentEvent};
use messages::{message_kind, warning};
use reading::read_latest;
use sending::send_text;
pub use single::{Found, HeldFile};
pub use upload::FileToSend;
// (Only the tests name it here.)
#[cfg(test)]
pub use watching::WATCH_TAIL;
use watching::{spawn_guarded_watch, watch_room};

/// Rooms watched at once.
pub const MAX_WATCHED: usize = 16;
/// Sends and reads running at once.
const MAX_TASKS: usize = 64;
/// Told for a request whose task panicked. How far it had come, nobody can say.
const STOPPED: &str = "the request stopped unexpectedly; for a send, the message may or may not \
                       have been sent";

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
            } => {
                let door = self.door.clone();
                let work = self.in_room(&room_id, async move |room, _| {
                    send_text(&door, &room, &text, key.as_ref()).await
                });
                self.run(request, "send", work, sent);
            }
            AgentCmd::Read {
                request,
                room_id,
                limit,
            } => {
                let limit = limit.clamp(1, proto::READ_MAX);
                // (The list as it is at each look: older messages may take a while to come.)
                let (door, ignored) = (self.door.clone(), self.ignored.clone());
                let work = self.in_room(&room_id, async move |room, _| {
                    let read = read_latest(&door, &room, limit, &ignored);
                    read.await.map(Page::from)
                });
                self.run(request, "read", work, read);
            }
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
                let work = self.in_room(&room_id, async move |room, _| {
                    single::reply(&door, &room, &event_id, &text, key.as_ref()).await
                });
                self.run(request, "answer", work, sent);
            }
            AgentCmd::Page {
                request,
                room_id,
                before,
                limit,
            } => {
                let limit = limit.clamp(1, proto::READ_MAX);
                let work = self.in_room(&room_id, async move |room, ignored| {
                    single::page(&room, &before, limit, &ignored).await
                });
                self.run(request, "page", work, read);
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
                let work = self.in_room(&room_id, async move |room, ignored| {
                    let (event_id, key) = (&event_id, key.as_ref());
                    single::edit(&door, &room, event_id, &signature, &text, key, &ignored).await
                });
                self.run(request, "edit", work, sent);
            }
            AgentCmd::React {
                request,
                room_id,
                event_id,
                key,
            } => {
                let door = self.door.clone();
                let work = self.in_room(&room_id, async move |room, ignored| {
                    single::react(&door, &room, &event_id, &key, &ignored).await
                });
                self.run(request, "react", work, |request, result| {
                    AgentEvent::Reacted { request, result }
                });
            }
            AgentCmd::Find {
                request,
                room_id,
                event_id,
            } => {
                let work = self.in_room(&room_id, async move |room, ignored| {
                    single::find(&room, &event_id, &ignored).await.map(Box::new)
                });
                let task = self.run(request, "find", work, |request, result| AgentEvent::Found {
                    request,
                    result,
                });
                self.files.extend(task.map(|task| (request, task)));
            }
            AgentCmd::Fetch { request, file } => {
                let client = self.client.clone();
                let work = Ok(async move { single::fetch(&client, &file).await });
                let task = self.run(request, "fetch", work, |request, result| {
                    AgentEvent::Fetched { request, result }
                });
                self.files.extend(task.map(|task| (request, task)));
            }
            AgentCmd::Upload {
                request,
                room_id,
                file,
            } => {
                let metadata = self.metadata;
                let door = self.door.clone();
                let work = self.in_room(&room_id, async move |room, _| {
                    upload::send(&door, &room, *file, metadata).await
                });
                let task = self.run(request, "upload", work, sent);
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

    /// `work` on a room, for [`Self::run`], or why it cannot begin. Handed on are the people whose
    /// messages are left out, as the list is now.
    fn in_room<F>(&self, room_id: &str, work: impl FnOnce(Room, IgnoredSet) -> F) -> Result<F> {
        let room = self.room(room_id)?;
        Ok(work(room, self.ignored.borrow().clone()))
    }

    /// Runs `work` in a task of its own and tells how it ended as `event` makes it: every
    /// request that is answered goes through here, and is answered also if `work` panics. It does
    /// not begin if too much is running, or if `work` says why it cannot; then that is told at
    /// once, and `None` comes back. `what`: a word for the log.
    fn run<T: Send + 'static>(
        &mut self,
        request: u64,
        what: &'static str,
        work: Result<impl Future<Output = Result<T>> + Send + 'static>,
        event: fn(u64, Result<T, String>) -> AgentEvent,
    ) -> Option<AbortHandle> {
        let work = if self.tasks.len() >= MAX_TASKS {
            Err(anyhow!("too many requests at once"))
        } else {
            work
        };
        let work = match work {
            Ok(work) => work,
            Err(err) => {
                self.emit(event(request, Err(explain_any(&err))));
                return None;
            }
        };
        let events = self.events.clone();
        let answers = events.clone();
        let work = async move {
            let result = work.await;
            if let Err(err) = &result {
                tracing::warn!(what, why = %logsafe::kind_any(err), "agent: a request failed");
            }
            let result = result.map_err(|err| explain_any(&err));
            let _ = answers.send(MatrixEvent::Agent(event(request, result)));
        };
        // Without an answer the client waits out its whole time, and `serve` counts the request
        // and keeps the place of its file for as long.
        let stopped = move || {
            let result = Err(STOPPED.to_owned());
            let _ = events.send(MatrixEvent::Agent(event(request, result)));
        };
        Some(
            self.tasks
                .spawn(run_or_reply_on_panic("agent::run", work, stopped)),
        )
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
                    reason: explain_any(&err),
                });
            }
        };
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let watcher = spawn_guarded_watch(
            room_id.clone(),
            events.clone(),
            watch_room(self.door.clone(), room, room_id.clone(), events, ignored),
        );
        self.watchers.insert(room_id, watcher);
    }
}

/// How a message that was to go out ended, whatever it is.
fn sent(request: u64, result: Result<String, String>) -> AgentEvent {
    AgentEvent::Sent { request, result }
}

/// What was read of a room, its end or what stands before a message.
fn read(request: u64, result: Result<Page, String>) -> AgentEvent {
    AgentEvent::Read { request, result }
}

#[cfg(test)]
pub(super) mod tests;
