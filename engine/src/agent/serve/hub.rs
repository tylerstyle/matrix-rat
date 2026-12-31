//! The one place that talks to the worker: it takes the requests of all connections, hands them on,
//! gives each answer to whoever asked, and tells the listeners the news of their rooms.
//!
//! What was asked and is not answered yet is in `open_requests.rs`, the listeners of a room are in
//! `listeners.rs`, and which room a name means is in `rooms.rs`. What is said over the socket is in
//! `connection.rs`.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::Instant;

use super::end::End;
use super::handle::{HubHandle, HubRequest, MAX_TRANSFERS, Reply, busy};
use super::listeners::{Listening, News, Watch};
use super::open_requests::{Open, OpenRequests};
use super::rooms::Known;
use super::{Limits, closing};
use crate::agent::proto::{self, Code, Refusal};
use crate::agent::retry::{RetryKey, Used};
use crate::matrix::{AgentCmd, AgentEvent, MatrixCmd, MatrixEvent, MatrixHandle};

/// Requests held until the account's rooms are known.
const MAX_WAITING: usize = 64;

/// Rooms watched at once (the worker's own limit).
const MAX_WATCHED: usize = crate::matrix::AGENT_MAX_WATCHED;

/// How often the hub looks for what has waited too long or has gone away.
const TIDY: Duration = Duration::from_secs(1);

/// The one place that talks to the worker.
pub struct Hub {
    pub(super) matrix: MatrixHandle,
    events: crate::matrix::MatrixEventRx,
    requests: mpsc::Receiver<HubRequest>,
    /// Turns true (or closes) when `serve` is stopping.
    closed: watch::Receiver<bool>,
    limits: Limits,
    logged_in: bool,
    /// The first sync of the session is through.
    pub(super) caught_up: bool,
    /// The joined rooms; `None` until the worker has told them once.
    pub(super) rooms: Option<Vec<Known>>,
    /// Requests that came before the rooms were known, since when.
    pub(super) waiting: Vec<(Instant, HubRequest)>,
    /// What the worker was asked and has not answered yet.
    open: OpenRequests,
    /// What the clients' retry keys were used for, in every session since the start.
    used: Used,
    /// By room id.
    pub(super) watched: HashMap<String, Watch>,
}

/// Hand-written: rooms, their names and messages stay out of logs; counts say enough.
impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("logged_in", &self.logged_in)
            .field("caught_up", &self.caught_up)
            .field("rooms", &self.rooms.as_ref().map(Vec::len))
            .field("waiting", &self.waiting.len())
            .field("open", &self.open)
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
            open: OpenRequests::default(),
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
            | MatrixEvent::EditNoted(_)
            | MatrixEvent::EditNotSent { .. }
            | MatrixEvent::EditUnsure(_)
            | MatrixEvent::NotDeleted(_)
            | MatrixEvent::MessageWent { .. }
            | MatrixEvent::MessagesFound(_)
            | MatrixEvent::FilesUnsure { .. }
            | MatrixEvent::NotSent(_)
            | MatrixEvent::AloneUnsure(_)
            | MatrixEvent::SendsWait { .. }
            | MatrixEvent::QueueWaits { .. }
            | MatrixEvent::BigUpload(_)
            | MatrixEvent::BigUploadsInterrupted { .. }
            | MatrixEvent::Waited(_)
            | MatrixEvent::NothingWaited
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
        self.open.refuse_all(&lost);
        for (room_id, watch) in &mut self.watched {
            // What the old session's watch told is no baseline for the new one: a
            // room that has none yet takes it from what the new watch tells first.
            watch.told = false;
            self.matrix.send(MatrixCmd::Agent(AgentCmd::Watch {
                room_id: room_id.clone(),
            }));
        }
    }

    fn session_over(&mut self, refusal: &Refusal) {
        for (_, request) in self.waiting.drain(..) {
            request.refuse(refusal.clone());
        }
        self.open.refuse_all(refusal);
        for (_, watch) in self.watched.drain() {
            watch.end(refusal);
        }
    }

    fn on_agent(&mut self, event: AgentEvent) {
        match event {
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
            AgentEvent::Sent { request, .. }
            | AgentEvent::Read { request, .. }
            | AgentEvent::Reacted { request, .. }
            | AgentEvent::Found { request, .. }
            | AgentEvent::Fetched { request, .. } => self.open.answered(request, event),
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

    pub(super) fn answer(&mut self, request: HubRequest) {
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
                let begun = proto::check_text(&text)
                    .and_then(|()| self.begin_sending(&room, key.as_ref(), ("send", &sent)));
                self.hand_on(begun, reply, |room_id, request, reply| {
                    // Made into a message by the worker, off this task.
                    let command = AgentCmd::Send {
                        request,
                        room_id,
                        text: sent,
                        key,
                    };
                    (command, Open::Text(reply))
                });
            }
            HubRequest::Read { room, limit, reply } => {
                let begun = self.begin(&room);
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::Read {
                        request,
                        room_id: room_id.clone(),
                        limit: limit.clamp(1, proto::READ_MAX),
                    };
                    (command, Open::Read { room_id, reply })
                });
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
                let begun = proto::check_text(&text)
                    .and_then(|()| self.begin_sending(&room, key.as_ref(), what));
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::Reply {
                        request,
                        room_id,
                        event_id,
                        text: sent,
                        key,
                    };
                    (command, Open::Text(reply))
                });
            }
            HubRequest::Page {
                room,
                before,
                limit,
                reply,
            } => {
                let begun = self.begin(&room);
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::Page {
                        request,
                        room_id: room_id.clone(),
                        before,
                        limit: limit.clamp(1, proto::READ_MAX),
                    };
                    (command, Open::Read { room_id, reply })
                });
            }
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
                let begun = proto::check_signed(&signature, &text)
                    .and_then(|()| self.begin_sending(&room, key.as_ref(), what));
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::Edit {
                        request,
                        room_id: room_id.clone(),
                        event_id,
                        signature,
                        text: sent,
                        key,
                    };
                    (command, Open::Edit { room_id, reply })
                });
            }
            HubRequest::React {
                room,
                event_id,
                key,
                reply,
            } => {
                let begun = proto::check_key(&key).and_then(|()| self.begin(&room));
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::React {
                        request,
                        room_id: room_id.clone(),
                        event_id,
                        key,
                    };
                    (command, Open::React { room_id, reply })
                });
            }
            HubRequest::Find {
                room,
                event_id,
                reply,
            } => {
                let begun = self.begin(&room);
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::Find {
                        request,
                        room_id: room_id.clone(),
                        event_id,
                    };
                    (command, Open::Find { room_id, reply })
                });
            }
            // (No room: the file was found in one.)
            HubRequest::Fetch { file, place, reply } => {
                let begun = self.open.number().map(|request| ((), request));
                self.hand_on(begun, reply, |(), request, reply| {
                    let command = AgentCmd::Fetch { request, file };
                    (command, Open::Fetch { reply, place })
                });
            }
            HubRequest::Room { room, reply } => {
                let _ = reply.send(self.resolve(&room));
            }
            // (Asked for again: the account may have left the room while the bytes came.)
            HubRequest::Upload {
                room_id,
                file,
                mark,
                reply,
            } => {
                let begun = self.begin_sending(&room_id, file.key.as_ref(), ("upload", mark));
                self.hand_on(begun, reply, |room_id, request, reply| {
                    let command = AgentCmd::Upload {
                        request,
                        room_id,
                        file,
                    };
                    (command, Open::Upload(reply))
                });
            }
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

    /// Hands a request that has `begun` on to the worker, and keeps who waits for the answer;
    /// `make` says what it is of both. One that could not begin is refused.
    fn hand_on<A, T>(
        &mut self,
        begun: Result<(A, u64), Refusal>,
        reply: Reply<T>,
        make: impl FnOnce(A, u64, Reply<T>) -> (AgentCmd, Open),
    ) {
        match begun {
            Ok((about, request)) => {
                let (command, open) = make(about, request, reply);
                self.matrix.send(MatrixCmd::Agent(command));
                self.open.insert(request, open);
            }
            Err(refusal) => {
                let _ = reply.send(Err(refusal));
            }
        }
    }

    /// The id of the room that `room` names, and a number for a request about it.
    fn begin(&mut self, room: &str) -> Result<(String, u64), Refusal> {
        let room_id = self.resolve(room)?;
        Ok((room_id, self.open.number()?))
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
        self.open.forget_gone();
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
        for request in self.open.give_up() {
            self.matrix
                .send(MatrixCmd::Agent(AgentCmd::GiveUp { request }));
        }
    }
}

#[cfg(test)]
mod tests;
