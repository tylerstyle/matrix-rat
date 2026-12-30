//! `matrix-rat serve`: the Matrix worker without the screen, behind the agent socket.
//!
//! Three parts, and what they share:
//!
//! - The **hub** ([`Hub`], `hub.rs`) is the only one that talks to the worker. It keeps what the
//!   worker tells (the joined rooms, whether the first sync is through), resolves room
//!   names, hands requests on as [`AgentCmd`](crate::matrix::AgentCmd)s and their answers back, and
//!   passes the news of watched rooms to the listeners. It asks the worker for nothing but these:
//!   send a text (also as an answer), read a room (its end, or what stands before a
//!   message), watch a room and stop watching it, change a signed message of the
//!   account's own, add a reaction, find and fetch the file of a message, and send a
//!   file whose bytes the client gave. It remembers what each key was used for with
//!   which a client may repeat a send ([`Used`](super::retry::Used)). What it has asked the
//!   worker and waits for is in `open_requests.rs`, which name means which room in `rooms.rs`,
//!   and who listens to a room in `listeners.rs`.
//! - A **connection** ([`connection()`], `connection.rs`) reads request lines and writes answers;
//!   it knows the hub only through [`HubHandle`] (`handle.rs`, with the requests there are). A
//!   file's bytes on their way over it are in `files.rs`.
//! - The **accept loop** ([`accept`], here) lets in this user's programs, a bounded number
//!   at a time.
//!
//! How `serve` starts and stops is here as well, and why it ended, with its exit codes, in
//! `end.rs`.
//!
//! Everything waits with a limit and keeps a bounded amount: a line, a queue of
//! requests, the messages held for a listener (one that does not read fast enough is
//! dropped, not buffered for), and two files at a time on their way to or from a client
//! (they are held in memory; `serve` writes none to the disk and reads none from it).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UnixListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};

use super::socket::{self, BindError, SocketFile};
use crate::config::Config;
use crate::logsafe;
use crate::matrix::{MatrixCmd, MatrixHandle, WorkerOptions};
use crate::paths::Paths;
use crate::runtime::StopSignals;

mod connection;
mod end;
mod files;
mod handle;
mod hub;
mod listeners;
mod open_requests;
mod rooms;

pub use connection::connection;
pub use end::{EXIT_NEED_LOGIN, EXIT_TEMPORARY, End, NeedLogin, exit_code};
pub use handle::HubHandle;
use handle::busy;
pub use hub::Hub;

/// The waits and sizes of a running `serve`. Tests make them small.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How long a connection may say nothing between two requests.
    pub idle: Duration,
    /// How long a request line may take from its first byte to its end.
    pub line: Duration,
    /// How long one line of an answer may wait for the client to read.
    pub write: Duration,
    /// How long a request waits for the Matrix side to answer.
    pub answer: Duration,
    /// How long a request waits for the account's rooms to be known.
    pub ready: Duration,
    /// How long a `listen` waits for the first sync to be through.
    pub sync: Duration,
    /// How long a `download` may take in all, from its request to its last byte.
    pub transfer: Duration,
    /// How long an `upload` may take in all, from its request to its answer.
    pub upload: Duration,
    /// How long the worker gets to stop.
    pub stop: Duration,
    /// How long, on stopping, the connections get to write down that it is over.
    pub grace: Duration,
    /// Messages held for a listener that is not reading; one more and it is dropped.
    pub backlog: usize,
    /// Connections served at once.
    pub connections: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(120),
            line: Duration::from_secs(10),
            write: Duration::from_secs(10),
            answer: Duration::from_secs(120),
            ready: Duration::from_secs(20),
            sync: Duration::from_secs(30),
            transfer: Duration::from_secs(60),
            upload: Duration::from_secs(120),
            stop: Duration::from_secs(5),
            grace: Duration::from_secs(2),
            backlog: 64,
            connections: 32,
        }
    }
}

/// Waits until `serve` is stopping (or whoever would say so is gone).
async fn closing(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

/// Lets in this user's programs, [`Limits::connections`] at a time; one more is told
/// that it is too many, anyone else is dropped without a word. When `serve` is
/// stopping, nobody new is let in, and those who are in get [`Limits::grace`] to
/// write down what they were told; what is left then is cut off.
pub async fn accept(listener: UnixListener, hub: HubHandle) {
    let slots = Arc::new(Semaphore::new(hub.limits.connections));
    let mut closed = hub.closed.clone();
    let mut connections = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = closing(&mut closed) => break,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(err) => {
                tracing::warn!(why = %logsafe::Why::Io(err.kind()), "agent socket: could not accept");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        while connections.try_join_next().is_some() {}
        if !socket::peer_is_us(&stream) {
            tracing::warn!("agent socket: a connection of another user was dropped");
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            // Said in one write, without waiting for it to be read.
            let line = format!("{}\n", busy().line());
            let refuse = async {
                if stream.writable().await.is_ok() {
                    let _ = stream.try_write(line.as_bytes());
                }
            };
            let _ = tokio::time::timeout(Duration::from_millis(200), refuse).await;
            continue;
        };
        let hub = hub.clone();
        connections.spawn(crate::crash::scope_survivable_task(async move {
            let (reader, writer) = stream.into_split();
            connection(reader, writer, hub).await;
            drop(slot);
        }));
    }
    drop(listener);
    let told = async { while connections.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(hub.limits.grace, told).await;
}

/// Why `serve` did not start.
#[derive(Debug)]
pub enum StartError {
    Session(End),
    Socket(BindError),
}

/// A running `serve`: the hub, the socket and its connections.
pub struct Served {
    matrix: MatrixHandle,
    #[cfg(test)]
    handle: HubHandle,
    limits: Limits,
    /// Says that `serve` is stopping, to the hub and to every connection.
    closing: watch::Sender<bool>,
    /// The socket's file; `None` once it has been removed.
    socket: Option<SocketFile>,
    /// The hub at work; `None` once it has ended.
    hub: Option<JoinHandle<Option<End>>>,
    /// Why it ended.
    end: Option<End>,
    accept: JoinHandle<()>,
}

/// Dropped without [`Served::stop`] (a start that was given up, a panic), nothing
/// is left running behind a socket whose file is gone: the hub and the connections
/// are cut off. (The worker ends when the last handle to it is gone.)
impl Drop for Served {
    fn drop(&mut self) {
        self.accept.abort();
        if let Some(hub) = &self.hub {
            hub.abort();
        }
    }
}

impl Served {
    /// Starts the worker on the profile's saved session and serves it; for tests
    /// against a real homeserver.
    #[cfg(test)]
    pub async fn start(
        paths: &Paths,
        secret_store: crate::matrix::SecretStoreMode,
        limits: Limits,
    ) -> Result<Self, StartError> {
        let (matrix, events) =
            crate::matrix::spawn_with(paths.clone(), WorkerOptions::agent(secret_store));
        Self::begin(matrix, events, &paths.agent_socket(), limits).await
    }

    /// Waits for the worker to be logged in, then opens the socket at `socket` and
    /// serves. On failure the worker has been told to stop.
    pub async fn begin(
        matrix: MatrixHandle,
        events: crate::matrix::MatrixEventRx,
        socket: &Path,
        limits: Limits,
    ) -> Result<Self, StartError> {
        let (closing, closed) = watch::channel(false);
        let (mut hub, handle) = Hub::new(matrix.clone(), events, limits, closed);
        if let Err(end) = hub.logged_in().await {
            stop_worker(&matrix, limits.stop).await;
            return Err(StartError::Session(end));
        }
        let (listener, socket) = match socket::bind(socket) {
            Ok(bound) => bound,
            Err(err) => {
                stop_worker(&matrix, limits.stop).await;
                return Err(StartError::Socket(err));
            }
        };
        Ok(Self {
            matrix,
            #[cfg(test)]
            handle: handle.clone(),
            limits,
            closing,
            socket: Some(socket),
            accept: tokio::spawn(accept(listener, handle)),
            hub: Some(tokio::spawn(async move { hub.run().await })),
            end: None,
        })
    }

    /// Waits until `serve` cannot go on. May be dropped while waiting and called
    /// again; once it has ended, it says so every time.
    pub async fn ended(&mut self) -> End {
        if let Some(hub) = &mut self.hub {
            let end = hub.await.ok().flatten().unwrap_or(End::WorkerGone);
            self.hub = None;
            self.end = Some(end);
        }
        self.end.unwrap_or(End::WorkerGone)
    }

    /// Stops serving: the socket's file is removed and nobody new is let in; whoever
    /// waits for an answer or listens is told that it is over, and the connections
    /// get a moment ([`Limits::grace`]) to write that down before they are closed;
    /// then the worker stops the way it does when the app quits.
    pub async fn stop(mut self) {
        let _ = self.closing.send(true);
        drop(self.socket.take());
        let grace = self.limits.grace;
        if let Some(mut hub) = self.hub.take()
            && tokio::time::timeout(grace, &mut hub).await.is_err()
        {
            hub.abort();
            let _ = hub.await;
        }
        // The accept loop waits for the connections itself, for as long.
        let wait = grace + Duration::from_secs(1);
        if tokio::time::timeout(wait, &mut self.accept).await.is_err() {
            self.accept.abort();
            let _ = (&mut self.accept).await;
        }
        stop_worker(&self.matrix, self.limits.stop).await;
    }

    #[cfg(test)]
    pub async fn unread(&self, room_id: &str) -> bool {
        self.handle.unread(room_id).await == Some(true)
    }

    #[cfg(test)]
    pub fn saw_survivable(&self) -> bool {
        self.handle
            .saw_survivable
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Tells the worker to stop and gives it a moment to do so (it stops syncing and
/// saves the session), then waits bounded for any unwinding `Client` to release its
/// SingleProcess SQLite/crypto store handles, without ever hanging on the way out.
async fn stop_worker(matrix: &MatrixHandle, limit: Duration) {
    matrix.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(limit, matrix.stopped()).await;
    let _ = matrix.client_slot().wait_until_dropped(limit).await;
}

/// How `config` has the worker of `serve` run; what in it was not understood goes to the
/// log, as there is no screen to say it on.
///
/// No back-pagination queue, so no search history and no backfills of every room: `serve`
/// reads, waits and sends in the rooms it is bound to, and never searches. The setting
/// `remove_picture_metadata` holds for every picture a client sends, and nothing a client
/// can say changes it.
pub(crate) fn worker_options(config: &Config) -> WorkerOptions {
    if let Some(notice) = config.ignored_notice() {
        // Our own setting names, nothing of the user's.
        tracing::warn!("{notice}");
    }
    WorkerOptions::serve(config.secret_store, config.picture_metadata())
}

/// `matrix-rat serve`, from the start of the worker to its end. The profile's lock is
/// held and logging is running. Says one line on stderr when the socket is open.
/// `config` counts as it is now, for as long as it runs.
pub async fn run(paths: &Paths, config: &Config) -> anyhow::Result<()> {
    let mut signals = StopSignals::new()?;
    let limits = Limits::default();
    let (matrix, events) = crate::matrix::spawn_with(paths.clone(), worker_options(config));
    let socket = paths.agent_socket();
    let starting = Served::begin(matrix.clone(), events, &socket, limits);
    let started = tokio::select! {
        started = starting => started,
        () = signals.stop() => {
            stop_worker(&matrix, limits.stop).await;
            return Ok(());
        }
    };
    let mut served = match started {
        Ok(served) => served,
        Err(StartError::Session(end)) => {
            tracing::error!(why = ?end, "serve: not started");
            return Err(end.into_error(&paths.profile));
        }
        Err(StartError::Socket(err)) => {
            tracing::error!("serve: the socket could not be opened");
            return Err(anyhow::Error::new(err).context(format!(
                "could not open the agent socket {}",
                socket.display()
            )));
        }
    };
    tracing::info!("serving");
    eprintln!("matrix-rat serve: ready");
    let end = tokio::select! {
        end = served.ended() => Some(end),
        () = signals.stop() => None,
    };
    served.stop().await;
    tracing::info!(why = ?end, "serve: stopped");
    match end {
        Some(end) => Err(end.into_error(&paths.profile)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
