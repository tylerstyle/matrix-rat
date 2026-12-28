//! `matrix-rat serve`: the Matrix worker without the screen, behind the agent socket.
//!
//! Three parts:
//!
//! - The **hub** ([`Hub`]) is the only one that talks to the worker. It keeps what the
//!   worker tells (the joined rooms, whether the first sync is through), resolves room
//!   names, hands requests on as [`AgentCmd`]s and their answers back, and passes the
//!   news of watched rooms to the listeners. It asks the worker for nothing but these:
//!   send a text (also as an answer), read a room (its end, or what stands before a
//!   message), watch a room and stop watching it, change a signed message of the
//!   account's own, add a reaction, find and fetch the file of a message, and send a
//!   file whose bytes the client gave. It remembers what each key was used for with
//!   which a client may repeat a send ([`Used`]).
//! - A **connection** ([`connection`]) reads request lines and writes answers; it
//!   knows the hub only through [`HubHandle`].
//! - The **accept loop** ([`accept`]) lets in this user's programs, a bounded number
//!   at a time.
//!
//! Everything waits with a limit and keeps a bounded amount: a line, a queue of
//! requests, the messages held for a listener (one that does not read fast enough is
//! dropped, not buffered for), and two files at a time on their way to or from a client
//! (they are held in memory; `serve` writes none to the disk and reads none from it).

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use super::filetype;
use super::proto::{
    self, Code, LineReader, Msg, Page, Read, Refusal, Request, RoomInfo, Trust, Upload,
};
use super::retry::{self, RetryKey, Used};
use super::socket::{self, BindError, SocketFile};
use crate::config::Config;
use crate::logsafe;
use crate::matrix::{
    AgentCmd, AgentEvent, FileToSend, Found, HeldFile, Hold, MatrixCmd, MatrixEvent, MatrixHandle,
    RoomCategory, RoomSummary, WorkerOptions,
};
use crate::paths::Paths;
use crate::runtime::StopSignals;

/// Requests held until the account's rooms are known.
const MAX_WAITING: usize = 64;
/// Requests the worker is busy with at once.
const MAX_PENDING: usize = 64;
/// Files fetched and handed over, or taken and sent, at once.
const MAX_TRANSFERS: usize = 2;
/// Rooms watched at once (the worker's own limit).
const MAX_WATCHED: usize = crate::matrix::AGENT_MAX_WATCHED;
/// Messages of a watched room that are remembered as told.
const SEEN_MAX: usize = 1000;
/// How often the hub looks for what has waited too long or has gone away.
const TIDY: Duration = Duration::from_secs(1);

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

type Reply<T> = oneshot::Sender<Result<T, Refusal>>;
/// Where the answer to a read goes: the room's id, and its messages.
type ReadReply = Reply<(String, Page)>;
/// The same for a reaction: whether it was there before.
type ReactReply = Reply<(String, bool)>;
/// The same for a message with a file.
type FindReply = Reply<(String, Box<Found>)>;

/// A file on its way to a client. As long as it is kept, it takes one of the
/// [`MAX_TRANSFERS`] places.
pub struct Transfer {
    bytes: Vec<u8>,
    place: OwnedSemaphorePermit,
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
    fn refuse(self, refusal: Refusal) {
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

/// A room being listened to: its id, and what happens in it from now on.
pub struct Listening {
    pub room_id: String,
    pub news: mpsc::Receiver<News>,
}

/// One thing a listener is told. The channel closing without an [`News::End`] means
/// the listener did not keep up and was dropped.
pub enum News {
    /// New at the room's end.
    Message(Box<Msg>),
    /// It was there before, and has changed.
    Changed(Box<Msg>),
    /// Something may be missing before the next message.
    Gap,
    End(Refusal),
}

/// Why `serve` cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// There is no session, or it needs a new login.
    NeedLogin,
    /// The saved session is there but could not be opened at this start: why.
    Held(Hold),
    /// The worker has stopped.
    WorkerGone,
}

impl End {
    /// What the user is told; `profile` is the user's own word for the account. The
    /// cause is in fixed words ([`Hold::cause`]): no file, account or error text.
    pub fn message(self, profile: &str) -> String {
        match self {
            Self::NeedLogin => format!(
                "this profile has no session that can be used. Log in once with \
                 `matrix-rat --profile {profile}` (the app shows what is wrong, if \
                 something is), then start `matrix-rat --profile {profile} serve` again"
            ),
            Self::Held(hold) if hold.passing() => format!(
                "the saved session could not be opened just now: {}. Once that is \
                 mended, start `matrix-rat --profile {profile} serve` again (a service \
                 that restarts on failure tries again by itself)",
                hold.cause()
            ),
            Self::Held(hold) => format!(
                "the saved session cannot be used here: {}. Open `matrix-rat --profile \
                 {profile}`, which says what to do, then start `matrix-rat --profile \
                 {profile} serve` again",
                hold.cause()
            ),
            Self::WorkerGone => "the Matrix side has stopped".to_owned(),
        }
    }
}

/// The exit code of `serve` when the profile has no session that can be used: what is
/// missing is a login (or a newer matrix-rat), which only a person can give.
/// `EX_CONFIG` of `sysexits.h`. A service can tell it from a failure worth a restart
/// (`RestartPreventExitStatus=78`).
pub const EXIT_NEED_LOGIN: u8 = 78;

/// The exit code of `serve` when the saved session could not be opened just now (a
/// locked keyring after boot, a store that could not be read): `EX_TEMPFAIL` of
/// `sysexits.h`. A service that restarts on failure tries again, as it should.
pub const EXIT_TEMPORARY: u8 = 75;

/// The exit code `serve`'s error asks for, if it asks for one of its own
/// ([`EXIT_NEED_LOGIN`], [`EXIT_TEMPORARY`]).
pub fn exit_code(err: &anyhow::Error) -> Option<u8> {
    if err.is::<NeedLogin>() {
        Some(EXIT_NEED_LOGIN)
    } else if err.is::<NotNow>() {
        Some(EXIT_TEMPORARY)
    } else {
        None
    }
}

/// `serve` did not start because the saved session could not be opened just now. The
/// text is [`End::message`].
pub struct NotNow(String);

/// Hand-written: the text names the profile.
impl std::fmt::Debug for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NotNow")
    }
}

impl std::fmt::Display for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotNow {}

/// `serve` ended, or did not start, because the profile needs a login. The text is
/// [`End::message`].
pub struct NeedLogin(String);

/// Hand-written: the text names the profile.
impl std::fmt::Debug for NeedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NeedLogin")
    }
}

impl std::fmt::Display for NeedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NeedLogin {}

impl End {
    /// The error `serve` ends with.
    fn into_error(self, profile: &str) -> anyhow::Error {
        let message = self.message(profile);
        match self {
            Self::Held(hold) if hold.passing() => anyhow::Error::new(NotNow(message)),
            Self::NeedLogin | Self::Held(_) => anyhow::Error::new(NeedLogin(message)),
            Self::WorkerGone => anyhow::anyhow!("{message}"),
        }
    }
}

/// A joined room as the hub knows it.
struct Known {
    info: RoomInfo,
    /// Its main address (`#name:server`), if it has one.
    alias: Option<String>,
    /// Something in it is unread for the account, by its own count or the server's.
    #[cfg(test)]
    unread: bool,
}

/// The messages of a watched room that were told (or were there when the watch
/// began), with a mark of what each said.
#[derive(Default)]
struct Seen {
    marks: HashMap<String, u64>,
    order: VecDeque<String>,
}

impl Seen {
    /// Whether `message` is new, or says something else than when it was noted last
    /// (edited, deleted, decrypted at last), or its sender is trusted differently
    /// (verified meanwhile, or no longer).
    fn note(&mut self, message: &Msg) -> bool {
        let mark = mark(message);
        match self.marks.get_mut(&message.event_id) {
            Some(known) if *known == mark => false,
            Some(known) => {
                *known = mark;
                true
            }
            None => {
                self.marks.insert(message.event_id.clone(), mark);
                self.order.push_back(message.event_id.clone());
                while self.order.len() > SEEN_MAX {
                    if let Some(oldest) = self.order.pop_front() {
                        self.marks.remove(&oldest);
                    }
                }
                true
            }
        }
    }
}

impl Seen {
    /// Notes all of `messages` (a room's newest, oldest first) and returns what of
    /// them is news: what is new at the room's end, and what changed (each with
    /// `true`). A message that was not known but stands before one that was is not
    /// news: it is history that was loaded meanwhile (a `read` that asked for more
    /// than was there), older than what has been told already.
    ///
    /// Also says whether something may be missing between what was known and these: none
    /// of them was, so more may have come than the worker tells at once.
    fn sift(&mut self, messages: Vec<Msg>) -> (Vec<(Msg, bool)>, bool) {
        let newest_known = messages
            .iter()
            .rposition(|message| self.marks.contains_key(&message.event_id));
        let gap = newest_known.is_none() && !self.marks.is_empty() && !messages.is_empty();
        let news = messages
            .into_iter()
            .enumerate()
            .filter_map(|(at, message)| {
                let known = self.marks.contains_key(&message.event_id);
                let differs = self.note(&message);
                let news = differs && (known || newest_known.is_none_or(|newest| at > newest));
                news.then_some((message, known))
            })
            .collect();
        (news, gap)
    }
}

/// What a message says, and how far its sender is trusted, as one number.
fn mark(message: &Msg) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (
        &message.kind,
        &message.body,
        message.edited,
        message.truncated,
        &message.warning,
        message.verified,
        &message.untrusted,
    )
        .hash(&mut hasher);
    hasher.finish()
}

/// A room the worker was asked to watch.
#[derive(Default)]
struct Watch {
    seen: Seen,
    /// The worker has told the room's messages at least once (in this session).
    told: bool,
    /// What was there before is noted, so what comes now is news. Not before the
    /// first sync of the session is through: what that brings is what was missed
    /// while `serve` was not running, not what is said now.
    baseline: bool,
    /// Listeners waiting for the baseline, since when.
    pending: Vec<(Instant, Reply<Listening>)>,
    listeners: Vec<mpsc::Sender<News>>,
}

impl Watch {
    fn attach(&mut self, room_id: &str, reply: Reply<Listening>, backlog: usize) {
        let (listener, news) = mpsc::channel(backlog.max(1));
        let listening = Listening {
            room_id: room_id.to_owned(),
            news,
        };
        // Gone meanwhile: nobody to listen.
        if reply.send(Ok(listening)).is_ok() {
            self.listeners.push(listener);
        }
    }

    /// From now on what the room's messages show is news, and those who waited for
    /// that are listening.
    fn begin(&mut self, room_id: &str, backlog: usize) {
        self.baseline = true;
        for (_, reply) in std::mem::take(&mut self.pending) {
            self.attach(room_id, reply, backlog);
        }
    }

    /// Hands `message` to every listener, as one that `changed` or as new.
    fn tell(&mut self, message: &Msg, changed: bool) {
        self.tell_all(|| {
            let message = Box::new(message.clone());
            if changed {
                News::Changed(message)
            } else {
                News::Message(message)
            }
        });
    }

    /// Hands what `news` makes to every listener that has room for it. One that has no
    /// room has not been reading for [`Limits::backlog`] messages and is dropped: its
    /// connection sees the channel close.
    fn tell_all(&mut self, news: impl Fn() -> News) {
        self.listeners
            .retain(|listener| match listener.try_send(news()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!("agent: a listener that did not keep up was dropped");
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
    }

    fn end(self, refusal: &Refusal) {
        for (_, reply) in self.pending {
            let _ = reply.send(Err(refusal.clone()));
        }
        for listener in self.listeners {
            let _ = listener.try_send(News::End(refusal.clone()));
        }
    }

    fn idle(&self) -> bool {
        self.pending.is_empty() && self.listeners.is_empty()
    }
}

/// The one place that talks to the worker.
pub struct Hub {
    matrix: MatrixHandle,
    events: crate::matrix::MatrixEventRx,
    requests: mpsc::Receiver<HubRequest>,
    /// Turns true (or closes) when `serve` is stopping.
    closed: watch::Receiver<bool>,
    limits: Limits,
    logged_in: bool,
    /// The first sync of the session is through.
    caught_up: bool,
    /// The joined rooms; `None` until the worker has told them once.
    rooms: Option<Vec<Known>>,
    /// Requests that came before the rooms were known, since when.
    waiting: Vec<(Instant, HubRequest)>,
    next_request: u64,
    sends: HashMap<u64, Reply<String>>,
    /// By request: the room's id, and where the answer goes.
    reads: HashMap<u64, (String, ReadReply)>,
    /// The same for edits (answered with the room's id), reactions, and messages looked
    /// up for their file.
    edits: HashMap<u64, (String, Reply<String>)>,
    reactions: HashMap<u64, (String, ReactReply)>,
    finds: HashMap<u64, (String, FindReply)>,
    /// Files that are being fetched, each with the place it takes.
    fetches: HashMap<u64, (Reply<Transfer>, OwnedSemaphorePermit)>,
    /// Files that are being sent. The worker has the place of each.
    uploads: HashMap<u64, Reply<String>>,
    /// What the clients' retry keys were used for, in every session since the start.
    used: Used,
    /// By room id.
    watched: HashMap<String, Watch>,
}

/// Hand-written: rooms, their names and messages stay out of logs; counts say enough.
impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("logged_in", &self.logged_in)
            .field("caught_up", &self.caught_up)
            .field("rooms", &self.rooms.as_ref().map(Vec::len))
            .field("waiting", &self.waiting.len())
            .field("sends", &self.sends.len())
            .field("reads", &self.reads.len())
            .field("edits", &self.edits.len())
            .field("reactions", &self.reactions.len())
            .field("finds", &self.finds.len())
            .field("fetches", &self.fetches.len())
            .field("uploads", &self.uploads.len())
            .field("watched", &self.watched.len())
            .field(
                "listeners",
                &self
                    .watched
                    .values()
                    .map(|watch| watch.listeners.len())
                    .sum::<usize>(),
            )
            .finish()
    }
}

impl Hub {
    /// `closed`: turns true, or closes, when `serve` is stopping.
    pub fn new(
        matrix: MatrixHandle,
        events: crate::matrix::MatrixEventRx,
        limits: Limits,
        closed: watch::Receiver<bool>,
    ) -> (Self, HubHandle) {
        let (sender, requests) = mpsc::channel(MAX_WAITING);
        let hub = Self {
            matrix,
            events,
            requests,
            closed: closed.clone(),
            limits,
            logged_in: false,
            caught_up: false,
            rooms: None,
            waiting: Vec::new(),
            next_request: 0,
            sends: HashMap::new(),
            reads: HashMap::new(),
            edits: HashMap::new(),
            reactions: HashMap::new(),
            finds: HashMap::new(),
            fetches: HashMap::new(),
            uploads: HashMap::new(),
            used: Used::default(),
            watched: HashMap::new(),
        };
        (
            hub,
            HubHandle {
                requests: sender,
                limits,
                transfers: Arc::new(Semaphore::new(MAX_TRANSFERS)),
                closed,
                #[cfg(test)]
                saw_survivable: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            },
        )
    }

    /// Waits for the worker to say that the saved session is in use. It is never
    /// given a login to try: without a session that works, this is the end.
    pub async fn logged_in(&mut self) -> Result<(), End> {
        loop {
            match self.events.recv().await {
                None => {
                    self.session_over(&Refusal::new(Code::Stopping, "the Matrix side has stopped"));
                    return Err(End::WorkerGone);
                }
                Some(event) => {
                    if let Some(end) = self.on_event(event) {
                        return Err(end);
                    }
                    if self.logged_in {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Serves until the session is over or the worker is gone (and says which), or
    /// until `serve` is stopping (`None`): then everyone who waits for an answer and
    /// everyone who listens is told so first.
    pub async fn run(&mut self) -> Option<End> {
        let mut tidy = tokio::time::interval(TIDY);
        tidy.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = self.events.recv() => match event {
                    None => {
                        self.session_over(&Refusal::new(
                            Code::Stopping,
                            "the Matrix side has stopped",
                        ));
                        return Some(End::WorkerGone);
                    }
                    Some(event) => {
                        if let Some(end) = self.on_event(event) {
                            return Some(end);
                        }
                    }
                },
                Some(request) = self.requests.recv() => self.on_request(request),
                _ = tidy.tick() => self.tidy(Instant::now()),
                () = closing(&mut self.closed) => {
                    self.session_over(&Refusal::stopping());
                    return None;
                }
            }
        }
    }

    fn on_event(&mut self, event: MatrixEvent) -> Option<End> {
        match event {
            MatrixEvent::NeedLogin { .. } | MatrixEvent::NeedReauth { .. } => {
                self.session_over(&Refusal::new(
                    Code::Stopping,
                    "the account's session has ended",
                ));
                return Some(End::NeedLogin);
            }
            // Not the session's end: what is in the way may pass (a keyring unlocked
            // later), and `serve` ends so that it can be started again.
            MatrixEvent::Blocked { hold, .. } => {
                self.session_over(&Refusal::new(
                    Code::Stopping,
                    "the account's session could not be opened",
                ));
                return Some(End::Held(hold));
            }
            MatrixEvent::WorkerCrashed | MatrixEvent::WorkerNeedsRestart => {
                self.session_over(&Refusal::new(Code::Stopping, "the Matrix side has stopped"));
                return Some(End::WorkerGone);
            }
            MatrixEvent::LoggedIn { .. } => {
                if self.logged_in {
                    self.session_restarted();
                }
                self.logged_in = true;
            }
            MatrixEvent::CaughtUp => {
                self.caught_up = true;
                let backlog = self.limits.backlog;
                for (room_id, watch) in &mut self.watched {
                    if watch.told && !watch.baseline {
                        watch.begin(room_id, backlog);
                    }
                }
            }
            MatrixEvent::Rooms(rooms) => self.on_rooms(rooms),
            MatrixEvent::Agent(event) => self.on_agent(event),
            // Everything else is for a screen: there is none.
            // Serve never logs out; the worker's clean-up is for the app's storage.
            // A token save that fails is logged by the worker, which tries again.
            MatrixEvent::LoggedOut
            | MatrixEvent::SessionRestarting
            | MatrixEvent::WorkerCrashing
            | MatrixEvent::LoginFailed(_)
            | MatrixEvent::LoginTooLateToStop
            | MatrixEvent::SessionSaved(_)
            | MatrixEvent::EarlierStores(_)
            | MatrixEvent::Queued { .. }
            | MatrixEvent::BrowserLoginUrl(_)
            | MatrixEvent::LoginQr { .. }
            | MatrixEvent::BrowserLoginBack { .. }
            | MatrixEvent::NewLogin
            | MatrixEvent::Sync(_)
            | MatrixEvent::SyncTrouble(_)
            | MatrixEvent::Recovery(_)
            | MatrixEvent::RecoverResult(_)
            | MatrixEvent::Timeline { .. }
            | MatrixEvent::TimelineReset { .. }
            | MatrixEvent::Paginated { .. }
            | MatrixEvent::PaginateFailed { .. }
            | MatrixEvent::PaginatedForwards { .. }
            | MatrixEvent::DetachedNew { .. }
            | MatrixEvent::JumpFailed { .. }
            | MatrixEvent::Typing { .. }
            | MatrixEvent::ActionFailed(_)
            | MatrixEvent::Error(_)
            | MatrixEvent::Image { .. }
            | MatrixEvent::ImageBytes { .. }
            | MatrixEvent::BrowserAnim { .. }
            | MatrixEvent::Security(_)
            | MatrixEvent::Verification(_)
            | MatrixEvent::CrossSigningSetUp(_)
            | MatrixEvent::Spaces(_)
            | MatrixEvent::Notice(_)
            | MatrixEvent::LateNotice(_)
            | MatrixEvent::SuppressedNotice { .. }
            | MatrixEvent::NoticeClicked { .. }
            | MatrixEvent::FileSaved { .. }
            | MatrixEvent::AudioFetched { .. }
            | MatrixEvent::VideoFetched { .. }
            | MatrixEvent::SpeechFetched { .. }
            | MatrixEvent::LinkPreview { .. }
            | MatrixEvent::Avatar { .. }
            | MatrixEvent::AvatarBytes { .. }
            | MatrixEvent::EmotePicture { .. }
            | MatrixEvent::Animation { .. }
            | MatrixEvent::EmoteBytes { .. }
            | MatrixEvent::UploadLimit(_)
            | MatrixEvent::FilesNotSent { .. }
            | MatrixEvent::FileOfSend { .. }
            | MatrixEvent::FileTakenOut { .. }
            | MatrixEvent::FilesSent(_)
            | MatrixEvent::FilesPartlySent { .. }
            | MatrixEvent::TextQueued(_)
            | MatrixEvent::TextNotSent { .. }
            | MatrixEvent::TextUnsure(_)
            | MatrixEvent::EditQueued(_)
            | MatrixEvent::EditNotSent { .. }
            | MatrixEvent::EditUnsure(_)
            | MatrixEvent::MessageWent { .. }
            | MatrixEvent::MessagesFound(_)
            | MatrixEvent::FilesUnsure { .. }
            | MatrixEvent::NotSent(_)
            | MatrixEvent::AloneUnsure(_)
            | MatrixEvent::SendsWait { .. }
            | MatrixEvent::BigUpload(_)
            | MatrixEvent::BigUploadsInterrupted { .. }
            | MatrixEvent::Waited(_)
            | MatrixEvent::DraftsCameBack { .. }
            | MatrixEvent::DraftsKept { .. }
            | MatrixEvent::RoomMembers { .. }
            | MatrixEvent::Manage(_)
            | MatrixEvent::SearchHistory(_)
            | MatrixEvent::SearchResults { .. }
            | MatrixEvent::Draft { .. }
            | MatrixEvent::DraftNotSaved { .. }
            | MatrixEvent::DraftSaved { .. }
            | MatrixEvent::IgnoredUsers(_)
            | MatrixEvent::IgnoreResult { .. }
            | MatrixEvent::ReportResult(_)
            | MatrixEvent::UserSearchResults { .. }
            | MatrixEvent::RoomPower { .. }
            | MatrixEvent::RoomBridges { .. }
            | MatrixEvent::PinnedEvents { .. }
            | MatrixEvent::PinnedList { .. }
            | MatrixEvent::ForwardResult { .. }
            | MatrixEvent::TryEnded { .. }
            | MatrixEvent::Devices(_)
            | MatrixEvent::Keywords(_)
            | MatrixEvent::Push(_)
            | MatrixEvent::Identity(_)
            | MatrixEvent::Saved(_)
            | MatrixEvent::DecryptionRetried { .. }
            | MatrixEvent::OwnProfile(_)
            | MatrixEvent::OwnProfileResult { .. }
            | MatrixEvent::Source { .. }
            | MatrixEvent::EditHistory { .. }
            | MatrixEvent::UserProfile { .. }
            | MatrixEvent::DirectoryResults(_)
            | MatrixEvent::DirectoryError { .. }
            | MatrixEvent::EmotePacks { .. }
            | MatrixEvent::ImagePackGlobalResult { .. }
            | MatrixEvent::Threads(_)
            | MatrixEvent::ThreadsFailed { .. }
            | MatrixEvent::DoctorStoreSizes { .. }
            | MatrixEvent::DoctorMediaMetrics { .. }
            | MatrixEvent::CallRinging(_)
            | MatrixEvent::CallStoppedRinging { .. }
            | MatrixEvent::CallDeclineResult { .. }
            | MatrixEvent::CallLink { .. }
            | MatrixEvent::DateEvent { .. }
            | MatrixEvent::Collect(_) => {}
        }
        None
    }

    /// The worker began a new session by itself (after an error): what it was asked
    /// is lost with the old one, and what was watched is asked for again.
    fn session_restarted(&mut self) {
        tracing::info!("agent: the session was started again");
        self.caught_up = false;
        let lost = Refusal::new(
            Code::Failed,
            "the connection to Matrix was started again; for a send, the message \
             may or may not have been sent",
        );
        self.refuse_all(&lost);
        for (room_id, watch) in &mut self.watched {
            // What the old session's watch told is no baseline for the new one: a
            // room that has none yet takes it from what the new watch tells first.
            watch.told = false;
            self.matrix.send(MatrixCmd::Agent(AgentCmd::Watch {
                room_id: room_id.clone(),
            }));
        }
    }

    /// Everyone who waits for an answer of the worker is told `refusal` instead.
    fn refuse_all(&mut self, refusal: &Refusal) {
        for (_, reply) in self.sends.drain().chain(self.uploads.drain()) {
            let _ = reply.send(Err(refusal.clone()));
        }
        for (_, (_, reply)) in self.reads.drain() {
            let _ = reply.send(Err(refusal.clone()));
        }
        for (_, (_, reply)) in self.edits.drain() {
            let _ = reply.send(Err(refusal.clone()));
        }
        for (_, (_, reply)) in self.reactions.drain() {
            let _ = reply.send(Err(refusal.clone()));
        }
        for (_, (_, reply)) in self.finds.drain() {
            let _ = reply.send(Err(refusal.clone()));
        }
        for (_, (reply, _)) in self.fetches.drain() {
            let _ = reply.send(Err(refusal.clone()));
        }
    }

    fn session_over(&mut self, refusal: &Refusal) {
        for (_, request) in self.waiting.drain(..) {
            request.refuse(refusal.clone());
        }
        self.refuse_all(refusal);
        for (_, watch) in self.watched.drain() {
            watch.end(refusal);
        }
    }

    fn on_rooms(&mut self, rooms: Vec<RoomSummary>) {
        let joined: Vec<Known> = rooms
            .into_iter()
            // An invitation is not a room of ours, and nothing here accepts one.
            .filter(|room| !matches!(room.category, RoomCategory::Invite | RoomCategory::Knock))
            // A room whose id cannot be handed out as it is cannot be named by
            // anyone: it is not listed and not reached. (An id is never cut.)
            .filter_map(|room| {
                let id = proto::clean_id(&room.id)?;
                Some((id, room))
            })
            .map(|(id, room)| Known {
                info: RoomInfo {
                    id,
                    name: proto::clean_line(&room.name, proto::MAX_NAME),
                    encrypted: room.encrypted,
                    direct: room.direct,
                },
                alias: room.alias,
                #[cfg(test)]
                unread: room.unread || room.server_notifications > 0,
            })
            .collect();
        self.rooms = Some(joined);
        // A watched room the account is no longer in has nothing more to say. (Not
        // judged before the first sync: the list may still be filling.)
        if self.caught_up {
            let gone: Vec<String> = self
                .watched
                .keys()
                .filter(|room_id| !self.is_joined(room_id))
                .cloned()
                .collect();
            for room_id in gone {
                if let Some(watch) = self.watched.remove(&room_id) {
                    watch.end(&Refusal::new(
                        Code::NotFound,
                        "the account is no longer in this room",
                    ));
                }
                self.matrix
                    .send(MatrixCmd::Agent(AgentCmd::Unwatch { room_id }));
            }
        }
        for (_, request) in std::mem::take(&mut self.waiting) {
            self.answer(request);
        }
    }

    fn is_joined(&self, room_id: &str) -> bool {
        self.rooms
            .iter()
            .flatten()
            .any(|known| known.info.id == room_id)
    }

    fn on_agent(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Sent { request, result } => {
                let sent = self.sends.remove(&request);
                if let Some(reply) = sent.or_else(|| self.uploads.remove(&request)) {
                    let sent = match result {
                        Ok(event_id) => proto::clean_id(&event_id).ok_or_else(|| {
                            Refusal::new(
                                Code::Failed,
                                "the message was sent, but the server named it with an id \
                                 that cannot be handed out",
                            )
                        }),
                        Err(reason) => Err(Refusal::failed(&reason)),
                    };
                    let _ = reply.send(sent);
                } else if let Some((room_id, reply)) = self.edits.remove(&request) {
                    // The message keeps its id; that of the edit is nobody's business.
                    let _ = reply.send(
                        result
                            .map(|_| room_id)
                            .map_err(|reason| Refusal::failed(&reason)),
                    );
                }
            }
            AgentEvent::Read { request, result } => {
                if let Some((room_id, reply)) = self.reads.remove(&request) {
                    let _ = reply.send(
                        result
                            .map(|page| (room_id, page))
                            .map_err(|reason| Refusal::failed(&reason)),
                    );
                }
            }
            AgentEvent::Watched { room_id, messages } => {
                let (caught_up, backlog) = (self.caught_up, self.limits.backlog);
                // Not watched any more: an answer that was on its way.
                let Some(watch) = self.watched.get_mut(&room_id) else {
                    return;
                };
                watch.told = true;
                let (news, gap) = watch.seen.sift(messages);
                if !watch.baseline {
                    // What was there before anyone listened is not news.
                    if caught_up {
                        watch.begin(&room_id, backlog);
                    }
                    return;
                }
                if gap {
                    watch.tell_all(|| News::Gap);
                }
                for (message, changed) in &news {
                    watch.tell(message, *changed);
                }
            }
            AgentEvent::WatchEnded { room_id, reason } => {
                if let Some(watch) = self.watched.remove(&room_id) {
                    watch.end(&Refusal::failed(&reason));
                }
            }
            AgentEvent::Reacted { request, result } => {
                if let Some((room_id, reply)) = self.reactions.remove(&request) {
                    let _ = reply.send(
                        result
                            .map(|already| (room_id, already))
                            .map_err(|reason| Refusal::failed(&reason)),
                    );
                }
            }
            AgentEvent::Found { request, result } => {
                if let Some((room_id, reply)) = self.finds.remove(&request) {
                    let _ = reply.send(
                        result
                            .map(|found| (room_id, found))
                            .map_err(|reason| Refusal::failed(&reason)),
                    );
                }
            }
            AgentEvent::Fetched { request, result } => {
                if let Some((reply, place)) = self.fetches.remove(&request) {
                    let _ = reply.send(
                        result
                            .map(|bytes| Transfer { bytes, place })
                            .map_err(|reason| Refusal::failed(&reason)),
                    );
                }
            }
        }
    }

    fn on_request(&mut self, request: HubRequest) {
        if self.rooms.is_some() {
            return self.answer(request);
        }
        // Right after the start: the answer waits for the rooms, for a while.
        if self.waiting.len() >= MAX_WAITING {
            request.refuse(busy());
        } else {
            self.waiting.push((Instant::now(), request));
        }
    }

    fn answer(&mut self, request: HubRequest) {
        match request {
            HubRequest::Rooms { reply } => {
                let rooms = self
                    .rooms
                    .iter()
                    .flatten()
                    .take(proto::MAX_ROOMS)
                    .map(|known| known.info.clone())
                    .collect();
                let _ = reply.send(Ok(rooms));
            }
            HubRequest::Send {
                room,
                text,
                key,
                reply,
            } => {
                let sent = proto::clean_outgoing(&text);
                let checked = proto::check_text(&text)
                    .and_then(|()| self.begin_sending(&room, key.as_ref(), ("send", &sent)));
                match checked {
                    Ok((room_id, request)) => {
                        // Made into a message by the worker, off this task.
                        self.matrix.send(MatrixCmd::Agent(AgentCmd::Send {
                            request,
                            room_id,
                            text: sent,
                            key,
                        }));
                        self.sends.insert(request, reply);
                    }
                    Err(refusal) => {
                        let _ = reply.send(Err(refusal));
                    }
                }
            }
            HubRequest::Read { room, limit, reply } => {
                let checked = self
                    .resolve(&room)
                    .and_then(|room_id| Ok((room_id, self.slot()?)));
                match checked {
                    Ok((room_id, request)) => {
                        self.matrix.send(MatrixCmd::Agent(AgentCmd::Read {
                            request,
                            room_id: room_id.clone(),
                            limit: limit.clamp(1, proto::READ_MAX),
                        }));
                        self.reads.insert(request, (room_id, reply));
                    }
                    Err(refusal) => {
                        let _ = reply.send(Err(refusal));
                    }
                }
            }
            HubRequest::Listen { room, reply } => self.listen(&room, reply),
            HubRequest::Answer {
                room,
                event_id,
                text,
                key,
                reply,
            } => {
                let sent = proto::clean_outgoing(&text);
                let what = ("reply", &event_id, &sent);
                let checked = proto::check_text(&text)
                    .and_then(|()| self.begin_sending(&room, key.as_ref(), what));
                match checked {
                    Ok((room_id, request)) => {
                        self.matrix.send(MatrixCmd::Agent(AgentCmd::Reply {
                            request,
                            room_id,
                            event_id,
                            text: sent,
                            key,
                        }));
                        self.sends.insert(request, reply);
                    }
                    Err(refusal) => {
                        let _ = reply.send(Err(refusal));
                    }
                }
            }
            HubRequest::Page {
                room,
                before,
                limit,
                reply,
            } => match self.begin(&room) {
                Ok((room_id, request)) => {
                    self.matrix.send(MatrixCmd::Agent(AgentCmd::Page {
                        request,
                        room_id: room_id.clone(),
                        before,
                        limit: limit.clamp(1, proto::READ_MAX),
                    }));
                    self.reads.insert(request, (room_id, reply));
                }
                Err(refusal) => {
                    let _ = reply.send(Err(refusal));
                }
            },
            HubRequest::Edit {
                room,
                event_id,
                signature,
                text,
                key,
                reply,
            } => {
                let sent = proto::clean_outgoing(&text);
                let what = ("edit", &event_id, &sent);
                let checked = proto::check_signed(&signature, &text)
                    .and_then(|()| self.begin_sending(&room, key.as_ref(), what));
                match checked {
                    Ok((room_id, request)) => {
                        self.matrix.send(MatrixCmd::Agent(AgentCmd::Edit {
                            request,
                            room_id: room_id.clone(),
                            event_id,
                            signature,
                            text: sent,
                            key,
                        }));
                        self.edits.insert(request, (room_id, reply));
                    }
                    Err(refusal) => {
                        let _ = reply.send(Err(refusal));
                    }
                }
            }
            HubRequest::React {
                room,
                event_id,
                key,
                reply,
            } => match proto::check_key(&key).and_then(|()| self.begin(&room)) {
                Ok((room_id, request)) => {
                    self.matrix.send(MatrixCmd::Agent(AgentCmd::React {
                        request,
                        room_id: room_id.clone(),
                        event_id,
                        key,
                    }));
                    self.reactions.insert(request, (room_id, reply));
                }
                Err(refusal) => {
                    let _ = reply.send(Err(refusal));
                }
            },
            HubRequest::Find {
                room,
                event_id,
                reply,
            } => match self.begin(&room) {
                Ok((room_id, request)) => {
                    self.matrix.send(MatrixCmd::Agent(AgentCmd::Find {
                        request,
                        room_id: room_id.clone(),
                        event_id,
                    }));
                    self.finds.insert(request, (room_id, reply));
                }
                Err(refusal) => {
                    let _ = reply.send(Err(refusal));
                }
            },
            HubRequest::Fetch { file, place, reply } => match self.slot() {
                Ok(request) => {
                    self.matrix
                        .send(MatrixCmd::Agent(AgentCmd::Fetch { request, file }));
                    self.fetches.insert(request, (reply, place));
                }
                Err(refusal) => {
                    let _ = reply.send(Err(refusal));
                }
            },
            HubRequest::Room { room, reply } => {
                let _ = reply.send(self.resolve(&room));
            }
            // (Asked for again: the account may have left the room while the bytes came.)
            HubRequest::Upload {
                room_id,
                file,
                mark,
                reply,
            } => match self.begin_sending(&room_id, file.key.as_ref(), ("upload", mark)) {
                Ok((room_id, request)) => {
                    self.matrix.send(MatrixCmd::Agent(AgentCmd::Upload {
                        request,
                        room_id,
                        file,
                    }));
                    self.uploads.insert(request, reply);
                }
                Err(refusal) => {
                    let _ = reply.send(Err(refusal));
                }
            },
            HubRequest::GivenUp => self.give_up(),
            #[cfg(test)]
            HubRequest::Unread { room_id, reply } => {
                let unread = self
                    .rooms
                    .iter()
                    .flatten()
                    .find(|known| known.info.id == room_id)
                    .map(|known| known.unread);
                let _ = reply.send(unread);
            }
        }
    }

    fn listen(&mut self, room: &str, reply: Reply<Listening>) {
        let room_id = match self.resolve(room) {
            Ok(room_id) => room_id,
            Err(refusal) => {
                let _ = reply.send(Err(refusal));
                return;
            }
        };
        if !self.watched.contains_key(&room_id) {
            if self.watched.len() >= MAX_WATCHED {
                let _ = reply.send(Err(busy()));
                return;
            }
            self.matrix.send(MatrixCmd::Agent(AgentCmd::Watch {
                room_id: room_id.clone(),
            }));
        }
        let backlog = self.limits.backlog;
        let watch = self.watched.entry(room_id.clone()).or_default();
        if watch.baseline {
            watch.attach(&room_id, reply, backlog);
        } else {
            watch.pending.push((Instant::now(), reply));
        }
    }

    /// The id of the room that `room` names, and a number for a request about it.
    fn begin(&mut self, room: &str) -> Result<(String, u64), Refusal> {
        let room_id = self.resolve(room)?;
        Ok((room_id, self.slot()?))
    }

    /// [`Self::begin`] for a message: `what` goes to the worker (a text as it is after
    /// [`proto::clean_outgoing`]), perhaps with a retry `key`, which must not have been used
    /// for something else in that room.
    fn begin_sending(
        &mut self,
        room: &str,
        key: Option<&RetryKey>,
        what: impl Hash,
    ) -> Result<(String, u64), Refusal> {
        let (room_id, request) = self.begin(room)?;
        if let Some(key) = key {
            self.used.note(&room_id, key, what)?;
        }
        Ok((room_id, request))
    }

    /// A number for a request to the worker, unless it is busy with too many.
    fn slot(&mut self) -> Result<u64, Refusal> {
        let pending = self.sends.len()
            + self.reads.len()
            + self.edits.len()
            + self.reactions.len()
            + self.finds.len()
            + self.fetches.len()
            + self.uploads.len();
        if pending >= MAX_PENDING {
            return Err(busy());
        }
        self.next_request += 1;
        Ok(self.next_request)
    }

    /// The id of the joined room that `room` names. The id of a joined room always
    /// means that room, whatever other rooms are called: nobody can take an id away
    /// by naming a room after it. In the same way, what has the form of an address
    /// (`#name:server`) is only ever the main address of a room, also when a room is
    /// named like that. Anything else (`#general` too) is the exact name of a room. If
    /// that fits several rooms, it is refused, and the refusal says nothing about them.
    fn resolve(&self, room: &str) -> Result<String, Refusal> {
        let wanted = room.trim();
        let rooms = || self.rooms.iter().flatten();
        if let Some(known) = rooms().find(|known| known.info.id == wanted) {
            return Ok(known.info.id.clone());
        }
        // What looks like an id is only ever an id: a room named after the id of a
        // room that was left must not stand in for it.
        if wanted.starts_with('!') {
            return Err(Refusal::new(
                Code::NotFound,
                "no joined room has that id, name or address",
            ));
        }
        let address = matrix_sdk::ruma::RoomAliasId::parse(wanted).is_ok();
        let mut fitting = rooms().filter(|known| {
            if address {
                known.alias.as_deref() == Some(wanted)
            } else {
                known.info.name == wanted
            }
        });
        match (fitting.next(), fitting.next()) {
            (Some(known), None) => Ok(known.info.id.clone()),
            (Some(_), Some(_)) => Err(Refusal::new(
                Code::Ambiguous,
                "ambiguous: several joined rooms have that name or address; use the \
                 room's id",
            )),
            _ => Err(Refusal::new(
                Code::NotFound,
                "no joined room has that id, name or address",
            )),
        }
    }

    /// Refuses what has waited too long, forgets who has gone away, and stops
    /// watching rooms nobody listens to.
    fn tidy(&mut self, now: Instant) {
        let ready = self.limits.ready;
        let late: Vec<(Instant, HubRequest)> = self
            .waiting
            .extract_if(.., |(since, _)| now.duration_since(*since) >= ready)
            .collect();
        for (_, request) in late {
            request.refuse(Refusal::new(
                Code::NotReady,
                "the account's rooms have not arrived yet; try again in a moment",
            ));
        }
        self.sends.retain(|_, reply| !reply.is_closed());
        self.reads.retain(|_, (_, reply)| !reply.is_closed());
        self.edits.retain(|_, (_, reply)| !reply.is_closed());
        self.reactions.retain(|_, (_, reply)| !reply.is_closed());
        self.give_up();
        let sync = self.limits.sync;
        let mut idle = Vec::new();
        for (room_id, watch) in &mut self.watched {
            let late: Vec<(Instant, Reply<Listening>)> = watch
                .pending
                .extract_if(.., |(since, reply)| {
                    reply.is_closed() || now.duration_since(*since) >= sync
                })
                .collect();
            for (_, reply) in late {
                let _ = reply.send(Err(Refusal::new(
                    Code::NotReady,
                    "the first sync with the server is not through yet; try again in a \
                     moment",
                )));
            }
            watch.listeners.retain(|listener| !listener.is_closed());
            if watch.idle() {
                idle.push(room_id.clone());
            }
        }
        for room_id in idle {
            self.watched.remove(&room_id);
            self.matrix
                .send(MatrixCmd::Agent(AgentCmd::Unwatch { room_id }));
        }
    }

    /// Stops what has to do with files and nobody waits for any more: the worker need
    /// not go on, and the place of a file is free again.
    fn give_up(&mut self) {
        let finds = self.finds.extract_if(|_, (_, reply)| reply.is_closed());
        let fetches = self.fetches.extract_if(|_, (reply, _)| reply.is_closed());
        let uploads = self.uploads.extract_if(|_, reply| reply.is_closed());
        let given_up: Vec<u64> = finds
            .map(|(request, _)| request)
            .chain(fetches.map(|(request, _)| request))
            .chain(uploads.map(|(request, _)| request))
            .collect();
        for request in given_up {
            self.matrix
                .send(MatrixCmd::Agent(AgentCmd::GiveUp { request }));
        }
    }
}

fn busy() -> Refusal {
    Refusal::new(
        Code::Busy,
        "too much is going on at once; try again in a moment",
    )
}

/// A connection's way to the hub.
#[derive(Clone)]
pub struct HubHandle {
    requests: mpsc::Sender<HubRequest>,
    limits: Limits,
    /// The places for files on their way ([`MAX_TRANSFERS`]).
    transfers: Arc<Semaphore>,
    /// Turns true (or closes) when `serve` is stopping.
    closed: watch::Receiver<bool>,
    #[cfg(test)]
    saw_survivable: Arc<std::sync::atomic::AtomicBool>,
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
    async fn make_room(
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
    async fn upload(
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
    async fn give_up(&self) {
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

// ----- a connection ---------------------------------------------------------------------

/// Serves one connection: request lines in, answers out, until the client goes away,
/// says nothing for too long, or sends what cannot be read.
pub async fn connection<R, W>(reader: R, mut writer: W, hub: HubHandle)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    #[cfg(test)]
    if crate::crash::is_survivable_task_for_test() {
        hub.saw_survivable
            .store(true, std::sync::atomic::Ordering::Release);
    }
    let limits = hub.limits;
    let mut closed = hub.closed.clone();
    let mut lines = LineReader::new(reader, proto::MAX_REQUEST_LINE);
    loop {
        let read = tokio::select! {
            read = lines.next(Some(limits.idle), Some(limits.line)) => read,
            // Nothing is being asked: nothing to say, and no reason to stay.
            () = closing(&mut closed) => return,
        };
        let line = match read {
            Ok(Read::Line(line)) => line,
            Ok(Read::Invalid) => {
                let refusal = Refusal::bad("the line is not UTF-8");
                if say(&mut writer, &refusal.line(), &limits).await {
                    continue;
                }
                return;
            }
            Ok(Read::TooLong) => {
                // Where the next line starts is unknown: said, and closed.
                let refusal = Refusal::new(
                    Code::TooLong,
                    format!(
                        "a request line may be {} bytes at most",
                        proto::MAX_REQUEST_LINE
                    ),
                );
                say(&mut writer, &refusal.line(), &limits).await;
                return;
            }
            Ok(Read::Stalled) => {
                let refusal = Refusal::new(Code::Timeout, "the line was not finished in time");
                say(&mut writer, &refusal.line(), &limits).await;
                return;
            }
            Ok(Read::Eof | Read::Idle) | Err(_) => return,
        };
        if line.trim().is_empty() {
            continue;
        }
        let going = match Request::parse(&line) {
            Err(refusal) => say(&mut writer, &refusal.line(), &limits).await,
            Ok(Request::Rooms) => match hub.rooms().await {
                Ok(rooms) => {
                    let mut going =
                        say(&mut writer, &proto::count_line(rooms.len()), &limits).await;
                    for room in &rooms {
                        going = going && say(&mut writer, &proto::room_line(room), &limits).await;
                    }
                    going
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Send { room, text, key }) => match hub.send(room, text, key).await {
                Ok(event_id) => say(&mut writer, &proto::sent_line(&event_id), &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Read { room, limit }) => match hub.read(room, limit).await {
                Ok((room_id, page)) => tell(&mut writer, &room_id, &page, &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Listen { room }) => match hub.listen(room).await {
                Ok(listening) => {
                    stream(&mut lines, &mut writer, listening, &limits).await;
                    // A stream is the last thing a connection does.
                    false
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Reply {
                room,
                event_id,
                text,
                key,
            }) => match hub.answer(room, event_id, text, key).await {
                Ok(event_id) => say(&mut writer, &proto::sent_line(&event_id), &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Page {
                room,
                before,
                limit,
            }) => match hub.page(room, before, limit).await {
                Ok((room_id, page)) => tell(&mut writer, &room_id, &page, &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Edit {
                room,
                event_id,
                signature,
                text,
                key,
            }) => match hub.edit(room, event_id.clone(), signature, text, key).await {
                Ok(room_id) => {
                    let line = proto::edited_line(&room_id, &event_id);
                    say(&mut writer, &line, &limits).await
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::React {
                room,
                event_id,
                key,
            }) => match hub.react(room, event_id.clone(), key).await {
                Ok((room_id, already)) => {
                    let line = proto::reacted_line(&room_id, &event_id, already);
                    say(&mut writer, &line, &limits).await
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Download { room, event_id }) => {
                download(&mut lines, &mut writer, &hub, room, event_id).await
            }
            Ok(Request::Upload(about)) => upload(&mut lines, &mut writer, &hub, about).await,
        };
        if !going {
            return;
        }
    }
}

/// Writes one line; `false` if the client is gone or does not read.
async fn say<W: AsyncWrite + Unpin>(writer: &mut W, line: &str, limits: &Limits) -> bool {
    proto::write_line(writer, line, limits.write).await.is_ok()
}

/// Writes down what the hub refused; `false` if the client is gone, or if the refusal
/// is that `serve` is stopping: then this was the connection's last word.
async fn refuse<W: AsyncWrite + Unpin>(writer: &mut W, refusal: &Refusal, limits: &Limits) -> bool {
    say(writer, &refusal.line(), limits).await && refusal.code != Code::Stopping
}

/// Writes the messages a `read` or a `page` found; `false` if the client is gone.
async fn tell<W: AsyncWrite + Unpin>(
    writer: &mut W,
    room_id: &str,
    page: &Page,
    limits: &Limits,
) -> bool {
    let mut going = say(writer, &proto::read_line(room_id, page), limits).await;
    for message in &page.messages {
        going = going && say(writer, &proto::message_line(message), limits).await;
    }
    going
}

/// A `download`: says which message it is, waits for the client to want its file, and
/// only then fetches it and hands it over. `false` if this was the connection's last
/// word: the client is gone, does not read, or said something else than it could.
///
/// The client judges whose message it is, by the users it was started with, which
/// `serve` does not know. What `serve` can judge itself it does as well: no file goes
/// out that is not from a verified sender, whatever the client asks for.
async fn download<R, W>(
    lines: &mut LineReader<R>,
    writer: &mut W,
    hub: &HubHandle,
    room: String,
    event_id: String,
) -> bool
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let limits = &hub.limits;
    let until = Instant::now() + limits.transfer;
    let (room_id, found) = match hub.find(room, event_id, until).await {
        Ok(found) => found,
        Err(refusal) => return refuse(writer, &refusal, limits).await,
    };
    let Found {
        message,
        name,
        file,
    } = *found;
    let line = proto::found_line(&room_id, &message, name.as_deref());
    if !say(writer, &line, limits).await {
        return false;
    }
    let mut closed = hub.closed.clone();
    let wanted = tokio::select! {
        wanted = lines.next(Some(limits.line), Some(limits.line)) => wanted,
        () = closing(&mut closed) => return false,
    };
    match wanted {
        Ok(Read::Line(line)) if proto::is_fetch(&line) => {}
        Ok(Read::Line(_)) => {
            let refusal = Refusal::bad("the message was told: ask for its file, or go away");
            say(writer, &refusal.line(), limits).await;
            return false;
        }
        // Turned down: nothing was fetched, and nothing will be.
        Ok(Read::Eof | Read::Idle | Read::Stalled | Read::TooLong | Read::Invalid) | Err(_) => {
            return false;
        }
    }
    if message.doubt(Trust::Verified).is_some() {
        let refusal = Refusal::new(
            Code::Failed,
            "the message is not from a verified sender; its file is not handed over",
        );
        return refuse(writer, &refusal, limits).await;
    }
    let file = match file {
        Ok(file) => file,
        Err(reason) => return refuse(writer, &Refusal::failed(reason), limits).await,
    };
    // From here on the client has nothing to say. Whatever comes from it, its end above
    // all, stops the transfer.
    let fetched = tokio::select! {
        fetched = hub.fetch(file, until) => fetched,
        () = lines.stirs() => return false,
    };
    let Transfer { bytes, place } = match fetched {
        Ok(transfer) => transfer,
        Err(refusal) => return refuse(writer, &refusal, limits).await,
    };
    // All of a long text is looked at to call it one: off this thread.
    let typed = tokio::task::spawn_blocking(move || {
        let mime = filetype::of(&bytes).mime;
        (bytes, mime)
    });
    let Ok((bytes, mime)) = typed.await else {
        let refusal = Refusal::failed("could not look at the file");
        return refuse(writer, &refusal, limits).await;
    };
    let hand_over = async {
        say(writer, &proto::file_line(bytes.len(), mime), limits).await
            && proto::write_bytes(writer, &bytes, limits.write)
                .await
                .is_ok()
    };
    let handed = tokio::select! {
        // Out of time half-way: the connection ends, which says that this is no file.
        handed = tokio::time::timeout_at(until, hand_over) => handed.unwrap_or(false),
        () = lines.stirs() => false,
    };
    drop(place);
    handed
}

/// An `upload`: finds the room and a place for the file, says that its bytes are
/// wanted, takes exactly as many as were stated, and has them sent. `false` if this was
/// the connection's last word: the client is gone, does not read, or sent something else
/// than it said it would. Then nothing is sent, as long as the file's message is not
/// with the server already. A refusal before the bytes were taken is the last word too:
/// if they come all the same, they must not be read as requests.
async fn upload<R, W>(
    lines: &mut LineReader<R>,
    writer: &mut W,
    hub: &HubHandle,
    about: Upload,
) -> bool
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let limits = &hub.limits;
    let until = Instant::now() + limits.upload;
    let Upload {
        room,
        name,
        bytes: count,
        signature,
        caption,
        reply_to,
        key,
    } = about;
    let mut closed = hub.closed.clone();
    let taken = async {
        // Until the bytes are wanted the client has nothing to say; one that is gone
        // needs no place.
        let early = || Refusal::bad("something came before the file was wanted");
        let (room_id, place) = tokio::select! {
            made = hub.make_room(room, until) => made?,
            () = lines.stirs() => return Err(early()),
        };
        if lines.has_stirred().await {
            return Err(early());
        }
        if !say(writer, &proto::wants_line(&room_id, count), limits).await {
            return Err(Refusal::new(Code::Timeout, "the answer was not read"));
        }
        let bytes = tokio::select! {
            bytes = tokio::time::timeout_at(until, lines.bytes(count, limits.write)) => {
                bytes.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
            }
            () = closing(&mut closed) => return Err(Refusal::stopping()),
        };
        match bytes {
            Ok(_) if lines.has_stirred().await => {
                Err(Refusal::bad("more came than the bytes that were stated"))
            }
            Ok(bytes) => Ok((room_id, place, bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => Err(Refusal::new(
                Code::Timeout,
                "the bytes of the file did not come in time",
            )),
            Err(_) => Err(Refusal::bad("fewer bytes came than were stated")),
        }
    };
    let (room_id, place, bytes) = match taken.await {
        Ok(taken) => taken,
        Err(mut refusal) => {
            refusal.message.push_str("; nothing was sent");
            say(writer, &refusal.line(), limits).await;
            return false;
        }
    };
    let file = Box::new(FileToSend {
        name,
        bytes,
        signature,
        caption: caption.as_deref().map(proto::clean_outgoing),
        reply_to,
        key,
        place,
    });
    let (file, mark) = match marked(file).await {
        Ok(marked) => marked,
        Err(refusal) => return refuse(writer, &refusal, limits).await,
    };
    // The client waits for the answer and has nothing to say until then. Whatever comes
    // from it, its end above all, stops the sending.
    let sent = tokio::select! {
        sent = hub.upload(room_id, file, mark, until) => sent,
        () = lines.stirs() => {
            hub.give_up().await;
            return false;
        }
    };
    match sent {
        Ok(event_id) => say(writer, &proto::sent_line(&event_id), limits).await,
        Err(mut refusal) => {
            if matches!(refusal.code, Code::Timeout | Code::Stopping) {
                hub.give_up().await;
                refusal
                    .message
                    .push_str("; the file may or may not have been sent");
            }
            refuse(writer, &refusal, limits).await
        }
    }
}

/// `file`, and what it is known by when it comes again, if its client means to repeat it.
async fn marked(file: Box<FileToSend>) -> Result<(Box<FileToSend>, Option<u64>), Refusal> {
    if file.key.is_none() {
        return Ok((file, None));
    }
    // All of its bytes are looked at: off this thread.
    tokio::task::spawn_blocking(move || {
        let about = (&file.name, &file.signature, &file.caption, &file.reply_to);
        let mark = retry::mark((about, &file.bytes));
        (file, Some(mark))
    })
    .await
    .map_err(|_| Refusal::failed("could not look at the file; nothing was sent"))
}

/// Waits until `serve` is stopping (or whoever would say so is gone).
async fn closing(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

/// Passes a room's news to a listener until it goes away (or says anything: while
/// listening there is nothing to ask), does not read, or the stream has to end.
async fn stream<R, W>(
    lines: &mut LineReader<R>,
    writer: &mut W,
    mut listening: Listening,
    limits: &Limits,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if !say(writer, &proto::listening_line(&listening.room_id), limits).await {
        return;
    }
    loop {
        tokio::select! {
            news = listening.news.recv() => match news {
                Some(News::Message(message)) => {
                    if !say(writer, &proto::message_line(&message), limits).await {
                        return;
                    }
                }
                Some(News::Changed(message)) => {
                    if !say(writer, &proto::changed_line(&message), limits).await {
                        return;
                    }
                }
                Some(News::Gap) => {
                    if !say(writer, &proto::gap_line(), limits).await {
                        return;
                    }
                }
                Some(News::End(refusal)) => {
                    say(writer, &refusal.line(), limits).await;
                    return;
                }
                None => {
                    let refusal = Refusal::new(
                        Code::TooSlow,
                        "dropped: messages came faster than they were read",
                    );
                    say(writer, &refusal.line(), limits).await;
                    return;
                }
            },
            _ = lines.next(None, None) => return,
        }
    }
}

// ----- the socket -----------------------------------------------------------------------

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
