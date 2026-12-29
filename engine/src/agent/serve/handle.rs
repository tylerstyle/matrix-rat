//! A connection's way to the hub: what it can ask ([`HubRequest`]), and [`HubHandle`], which asks
//! it and waits for the answer with a limit.
//!
//! How the hub answers is in `hub.rs`; what a client writes over the socket is in
//! [`crate::agent::proto`].

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::time::Instant;

use super::Limits;
use super::listeners::Listening;
use crate::agent::proto::{Code, Page, Refusal, RoomInfo};
use crate::agent::retry::RetryKey;
use crate::matrix::{FileToSend, Found, HeldFile};

/// Files fetched and handed over, or taken and sent, at once.
pub(super) const MAX_TRANSFERS: usize = 2;

pub(super) type Reply<T> = oneshot::Sender<Result<T, Refusal>>;

/// Where the answer to a read goes: the room's id, and its messages.
pub(super) type ReadReply = Reply<(String, Page)>;

/// The same for a reaction: whether it was there before.
pub(super) type ReactReply = Reply<(String, bool)>;

/// The same for a message with a file.
pub(super) type FindReply = Reply<(String, Box<Found>)>;

/// A file on its way to a client. As long as it is kept, it takes one of the
/// [`MAX_TRANSFERS`] places.
pub struct Transfer {
    pub(super) bytes: Vec<u8>,
    pub(super) place: OwnedSemaphorePermit,
}

/// What a connection asks of the hub. A `key`: the client may ask for the same again, and
/// the message is to be there once.
pub enum HubRequest {
    Rooms {
        reply: Reply<Vec<RoomInfo>>,
    },
    Send {
        room: String,
        text: String,
        key: Option<RetryKey>,
        reply: Reply<String>,
    },
    Read {
        room: String,
        limit: usize,
        reply: ReadReply,
    },
    Listen {
        room: String,
        reply: Reply<Listening>,
    },
    Answer {
        room: String,
        event_id: String,
        text: String,
        key: Option<RetryKey>,
        reply: Reply<String>,
    },
    Page {
        room: String,
        before: String,
        limit: usize,
        reply: ReadReply,
    },
    /// Answered with the room's id.
    Edit {
        room: String,
        event_id: String,
        signature: String,
        text: String,
        key: Option<RetryKey>,
        reply: Reply<String>,
    },
    React {
        room: String,
        event_id: String,
        key: String,
        reply: ReactReply,
    },
    Find {
        room: String,
        event_id: String,
        reply: FindReply,
    },
    /// Fetch a file that was found; `place`: one of the [`MAX_TRANSFERS`].
    Fetch {
        file: HeldFile,
        place: OwnedSemaphorePermit,
        reply: Reply<Transfer>,
    },
    /// Which room this is: its id.
    Room {
        room: String,
        reply: Reply<String>,
    },
    /// Send a file, all of whose bytes are there. `mark`: what it is known by again, if its
    /// client may send it once more.
    Upload {
        room_id: String,
        file: Box<FileToSend>,
        mark: Option<u64>,
        reply: Reply<String>,
    },
    /// Somebody who waited for an answer has gone: what was asked need not go on.
    GivenUp,
    /// Whether the account has something unread in a room, as the worker told last.
    #[cfg(test)]
    Unread {
        room_id: String,
        reply: oneshot::Sender<Option<bool>>,
    },
}

impl HubRequest {
    pub(super) fn refuse(self, refusal: Refusal) {
        match self {
            Self::Rooms { reply } => {
                let _ = reply.send(Err(refusal));
            }
            Self::Send { reply, .. }
            | Self::Answer { reply, .. }
            | Self::Edit { reply, .. }
            | Self::Room { reply, .. }
            | Self::Upload { reply, .. } => {
                let _ = reply.send(Err(refusal));
            }
            Self::GivenUp => {}
            Self::Read { reply, .. } | Self::Page { reply, .. } => {
                let _ = reply.send(Err(refusal));
            }
            Self::React { reply, .. } => {
                let _ = reply.send(Err(refusal));
            }
            Self::Find { reply, .. } => {
                let _ = reply.send(Err(refusal));
            }
            Self::Fetch { reply, .. } => {
                let _ = reply.send(Err(refusal));
            }
            Self::Listen { reply, .. } => {
                let _ = reply.send(Err(refusal));
            }
            #[cfg(test)]
            Self::Unread { reply, .. } => {
                let _ = reply.send(None);
            }
        }
    }
}

pub(super) fn busy() -> Refusal {
    Refusal::new(
        Code::Busy,
        "too much is going on at once; try again in a moment",
    )
}

/// A connection's way to the hub.
#[derive(Clone)]
pub struct HubHandle {
    pub(super) requests: mpsc::Sender<HubRequest>,
    pub(super) limits: Limits,
    /// The places for files on their way ([`MAX_TRANSFERS`]).
    pub(super) transfers: Arc<Semaphore>,
    /// Turns true (or closes) when `serve` is stopping.
    pub(super) closed: watch::Receiver<bool>,
    #[cfg(test)]
    pub(super) saw_survivable: Arc<std::sync::atomic::AtomicBool>,
}

impl HubHandle {
    /// Asks the hub and waits for its answer, for `limit` at most.
    async fn ask<T>(
        &self,
        limit: Duration,
        request: impl FnOnce(Reply<T>) -> HubRequest,
    ) -> Result<T, Refusal> {
        let (reply, answer) = oneshot::channel();
        let asked = async {
            self.requests
                .send(request(reply))
                .await
                .map_err(|_| Refusal::stopping())?;
            answer.await.map_err(|_| Refusal::stopping())?
        };
        match tokio::time::timeout(limit, asked).await {
            Ok(answer) => answer,
            Err(_) => Err(Refusal::new(Code::Timeout, "no answer in time")),
        }
    }

    pub async fn rooms(&self) -> Result<Vec<RoomInfo>, Refusal> {
        let limit = self.limits.ready + self.limits.write;
        self.ask(limit, |reply| HubRequest::Rooms { reply }).await
    }

    pub async fn send(
        &self,
        room: String,
        text: String,
        key: Option<RetryKey>,
    ) -> Result<String, Refusal> {
        let limit = self.limits.ready + self.limits.answer;
        self.ask(limit, |reply| HubRequest::Send {
            room,
            text,
            key,
            reply,
        })
        .await
    }

    pub async fn read(&self, room: String, limit: usize) -> Result<(String, Page), Refusal> {
        let wait = self.limits.ready + self.limits.answer;
        self.ask(wait, |reply| HubRequest::Read { room, limit, reply })
            .await
    }

    pub async fn listen(&self, room: String) -> Result<Listening, Refusal> {
        let limit = self.limits.ready + self.limits.sync + self.limits.write;
        self.ask(limit, |reply| HubRequest::Listen { room, reply })
            .await
    }

    pub async fn answer(
        &self,
        room: String,
        event_id: String,
        text: String,
        key: Option<RetryKey>,
    ) -> Result<String, Refusal> {
        let limit = self.limits.ready + self.limits.answer;
        self.ask(limit, |reply| HubRequest::Answer {
            room,
            event_id,
            text,
            key,
            reply,
        })
        .await
    }

    pub async fn page(
        &self,
        room: String,
        before: String,
        limit: usize,
    ) -> Result<(String, Page), Refusal> {
        let wait = self.limits.ready + self.limits.answer;
        self.ask(wait, |reply| HubRequest::Page {
            room,
            before,
            limit,
            reply,
        })
        .await
    }

    pub async fn edit(
        &self,
        room: String,
        event_id: String,
        signature: String,
        text: String,
        key: Option<RetryKey>,
    ) -> Result<String, Refusal> {
        let limit = self.limits.ready + self.limits.answer;
        self.ask(limit, |reply| HubRequest::Edit {
            room,
            event_id,
            signature,
            text,
            key,
            reply,
        })
        .await
    }

    pub async fn react(
        &self,
        room: String,
        event_id: String,
        key: String,
    ) -> Result<(String, bool), Refusal> {
        let limit = self.limits.ready + self.limits.answer;
        self.ask(limit, |reply| HubRequest::React {
            room,
            event_id,
            key,
            reply,
        })
        .await
    }

    /// The message a `download` is about, and its file, not fetched. `until`: when the
    /// download has to be over.
    pub async fn find(
        &self,
        room: String,
        event_id: String,
        until: Instant,
    ) -> Result<(String, Box<Found>), Refusal> {
        let limit = until.saturating_duration_since(Instant::now());
        self.ask(limit, |reply| HubRequest::Find {
            room,
            event_id,
            reply,
        })
        .await
    }

    /// The bytes of a file that was found, as soon as one of the [`MAX_TRANSFERS`]
    /// places is free.
    pub async fn fetch(&self, file: HeldFile, until: Instant) -> Result<Transfer, Refusal> {
        let place = self.place(until).await?;
        let limit = until.saturating_duration_since(Instant::now());
        self.ask(limit, |reply| HubRequest::Fetch { file, place, reply })
            .await
    }

    /// One of the [`MAX_TRANSFERS`] places, as soon as it is free.
    async fn place(&self, until: Instant) -> Result<OwnedSemaphorePermit, Refusal> {
        let place = self.transfers.clone().acquire_owned();
        match tokio::time::timeout_at(until, place).await {
            Ok(Ok(place)) => Ok(place),
            Ok(Err(_)) => Err(Refusal::stopping()),
            Err(_) => Err(busy()),
        }
    }

    /// The id of the room that an `upload` names, and a place for its file.
    pub(super) async fn make_room(
        &self,
        room: String,
        until: Instant,
    ) -> Result<(String, OwnedSemaphorePermit), Refusal> {
        let limit = until.saturating_duration_since(Instant::now());
        let room_id = self
            .ask(limit, |reply| HubRequest::Room { room, reply })
            .await?;
        Ok((room_id, self.place(until).await?))
    }

    /// Sends a file; the id of its event. Dropped, or out of time, it has to be
    /// [given up](Self::give_up).
    pub(super) async fn upload(
        &self,
        room_id: String,
        file: Box<FileToSend>,
        mark: Option<u64>,
        until: Instant,
    ) -> Result<String, Refusal> {
        let limit = until.saturating_duration_since(Instant::now());
        self.ask(limit, |reply| HubRequest::Upload {
            room_id,
            file,
            mark,
            reply,
        })
        .await
    }

    /// Has the hub stop what this connection asked for and does not wait for any more:
    /// now, and not when it tidies up the next time.
    pub(super) async fn give_up(&self) {
        let _ = self.requests.send(HubRequest::GivenUp).await;
    }

    #[cfg(test)]
    pub async fn unread(&self, room_id: &str) -> Option<bool> {
        let (reply, answer) = oneshot::channel();
        let request = HubRequest::Unread {
            room_id: room_id.to_owned(),
            reply,
        };
        self.requests.send(request).await.ok()?;
        answer.await.ok()?
    }
}
