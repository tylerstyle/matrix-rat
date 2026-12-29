//! The one place that talks to the worker: it takes the requests of all connections, hands them on,
//! gives each answer to whoever asked, and tells the listeners the news of their rooms.
//!
//! What is said over the socket is in `connection.rs`, the listeners of a room are in
//! `listeners.rs`, and which room a name means is in `rooms.rs`.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::time::Instant;

use super::end::End;
use super::handle::{
    FindReply, HubHandle, HubRequest, MAX_TRANSFERS, ReactReply, ReadReply, Reply, Transfer, busy,
};
use super::listeners::{Listening, News, Watch};
use super::rooms::Known;
use super::{Limits, closing};
use crate::agent::proto::{self, Code, Refusal};
use crate::agent::retry::{RetryKey, Used};
use crate::matrix::{AgentCmd, AgentEvent, MatrixCmd, MatrixEvent, MatrixHandle};

/// Requests held until the account's rooms are known.
const MAX_WAITING: usize = 64;

/// Requests the worker is busy with at once.
const MAX_PENDING: usize = 64;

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

#[cfg(test)]
mod tests;
