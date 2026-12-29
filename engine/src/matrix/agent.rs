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

use anyhow::{Result, anyhow, bail};
use matrix_sdk::{Client, Room};
use tokio::sync::watch;

use super::MatrixEvent;
use super::direct::Door;
use super::safety::IgnoredSet;
use crate::agent::proto::{self, Page};
use crate::agent::retry::RetryKey;
use crate::logsafe;
use crate::picture_metadata::Metadata;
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

#[cfg(test)]
pub(super) mod tests;
