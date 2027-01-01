//! What the worker tells the app: [`MatrixEvent`], and what of an event may stand in the log (its
//! name and sizes, never what somebody wrote, nor an id).
//!
//! The app takes each of them in `App::on_matrix`; on the way there `matrix/channel.rs` lets a
//! newer list of the same kind replace the older one.

use anyhow::Result;

#[cfg(doc)]
use super::MatrixCmd;
use super::{
    DateJumpError, DetachedTimeline, RecoveryStatus, Retried, RoomSummary, SyncStatus, SyncTrouble,
    UserMatch,
};
#[cfg(not(target_family = "wasm"))]
use crate::matrix::agent::AgentEvent;
use crate::matrix::auth::Hold;
use crate::matrix::big_upload::{BigUploadUpdate, Interrupted};
use crate::matrix::calls::RingingCall;
use crate::matrix::collect::CollectEvent;
use crate::matrix::devices::DevicesEvent;
use crate::matrix::direct::Attempt;
use crate::matrix::directory::DirectoryPage;
use crate::matrix::emotes::EmoteCatalog;
use crate::matrix::held_up::HeldUp;
use crate::matrix::identity::IdentityEvent;
use crate::matrix::keywords::KeywordsEvent;
use crate::matrix::lanes::Waiting;
use crate::matrix::manage::ManageEvent;
use crate::matrix::notify::Notice;
use crate::matrix::people::{OwnProfile, OwnProfileAction, UserProfile};
use crate::matrix::push::PushEvent;
use crate::matrix::qr_login::QrLoginStep;
use crate::matrix::recovery::Recovered;
use crate::matrix::rooms::noted::NotedEdit;
use crate::matrix::saved::SavedEvent;
use crate::matrix::search::SearchHit;
use crate::matrix::search_history::HistoryRun;
use crate::matrix::session::ReauthTarget;
use crate::matrix::source::{EditHistory, EventSource};
use crate::matrix::spaces::SpaceSummary;
use crate::matrix::threads::ThreadPage;
use crate::matrix::verify::{Security, SetUpOutcome, VerifyUpdate};
use crate::matrix::waited::{Queued, Waited};
use crate::model::{ItemRef, Message, PinnedMessage, RoomPower};

pub enum MatrixEvent {
    /// No usable session; show the login form. `reason` explains a failed restore.
    NeedLogin {
        reason: Option<String>,
    },
    /// The saved session is there but could not be opened at this start (`hold` says
    /// why, `reason` what the login screen says). It has not ended: nothing of it is
    /// tidied away, and the login screen offers "Try again" ([`MatrixCmd::RetryRestore`])
    /// first; a login (none for [`Hold::Newer`]) makes a new device.
    Blocked {
        hold: Hold,
        reason: String,
    },
    LoginFailed(String),
    /// The login the user stopped ([`MatrixCmd::CancelLogin`]) had begun to be saved, or
    /// failed and is being logged out again, and is finished: [`Self::LoggedIn`] or
    /// [`Self::LoginFailed`] follows. One that was stopped in time ends without a word.
    LoginTooLateToStop,
    /// Whether the session's refreshed tokens are saved: `false` when a save failed
    /// (the worker tries again every `TOKENS_RETRY` until one works), `true` once one
    /// worked after that. Without them, the next start would find a used-up token.
    SessionSaved(bool),
    /// The page the user has to open to continue a browser login.
    BrowserLoginUrl(String),
    /// How far the login by a code ([`MatrixCmd::LoginQr`]) has come.
    LoginQr {
        request: u64,
        step: QrLoginStep,
    },
    /// The browser's, after `NeedLogin` or `NeedReauth` at a page start: a login by the
    /// browser came back without a session. `homeserver` is the one typed for it (a new
    /// login's), for the login screen to show again; `again`: it starts again by itself
    /// at once (after `invalid_client`), as if the user had asked.
    BrowserLoginBack {
        homeserver: Option<String>,
        again: bool,
    },
    /// A login (also one again, to a session that had ended) opened the session that
    /// [`Self::LoggedIn`] tells of next. A saved session opened again comes without it.
    NewLogin,
    LoggedIn {
        user_id: String,
    },
    /// Before `LoggedIn`, once for each time it has got some: the store has got drafts for these
    /// rooms and threads, of texts that waited when an earlier session ended ([`Waited`]).
    /// Whatever is kept for them, here or in the drafts file, was written before anybody knew of
    /// that: it goes below, and takes the place of nothing there. In all other places there is
    /// nothing from an older store: the app relies on that.
    DraftsCameBack {
        /// None: there may be some anywhere, the store could not tell, or an older one could not be
        /// looked into in time.
        places: Option<Vec<(String, Option<String>)>>,
        /// The number of the note in the store that names all of them. Until the user was told,
        /// every start of the worker says it again: with a number that the app has heard it is no
        /// news, and what the user has done there since is newer. None: no note has them all.
        note: Option<u64>,
    },
    /// Of the drafts in [`MatrixCmd::KeepDrafts`] the store of the session that has ended has
    /// these for certain, and gives them to the next one: the app lets go of its own. Those that
    /// could not be written are not named, and stay the app's.
    DraftsKept {
        user_id: String,
        places: Vec<(String, Option<String>)>,
        /// It has noted how much else was not sent, too, and the next one tells it.
        noted: bool,
    },
    /// After `LoggedIn`: how many stores set aside at earlier logins of the same account
    /// are kept here. A logout deletes them with the session, so its confirmation says
    /// so; those of other accounts stay.
    EarlierStores(usize),
    /// Whether something waits to be sent: the answer to [`MatrixCmd::AskQueued`], or, without
    /// a request, what is said after `NeedReauth` of the session that waits for a login again.
    Queued {
        request: Option<u64>,
        queued: Queued,
        /// The rooms and threads that have a draft in the store. None with `Unknown`.
        drafts: Vec<(String, Option<String>)>,
    },
    /// The user logged out (`MatrixCmd::Logout`) and the session's files here are
    /// gone. What the account kept in the app's storage (saved messages, kept notes)
    /// is the app's to remove. Comes before the `NeedLogin` that follows; a session
    /// that merely ended (expired, or logged out from elsewhere) sends none.
    LoggedOut,
    Sync(SyncStatus),
    /// The sync's last failure in this session (sent with each one, and when the sync
    /// holds again: then without the reload offer).
    SyncTrouble(SyncTrouble),
    /// The first sync of the session is through: what was missed while the app was
    /// not running has arrived (or is arriving in the open room right now). Sent
    /// once per session.
    CaughtUp,
    Rooms(Vec<RoomSummary>),
    Recovery(RecoveryStatus),
    /// Outcome of [`MatrixCmd::Recover`]: `Err` carries a message for the user.
    RecoverResult(Result<Recovered, String>),
    /// The complete, current content of the open room's timeline.
    Timeline {
        room_id: String,
        generation: u64,
        messages: Vec<Message>,
        /// The oldest message of the room is loaded; there is no more history.
        reached_start: bool,
        /// `Some` when this timeline is a detached `/context` view rather than live.
        detached: Option<DetachedTimeline>,
    },
    /// The open room's timeline lost what it had loaded and starts again from its
    /// latest messages: the SDK cleared it (a sync that missed messages keeps only
    /// those after the gap; an ignore-list change empties it). Sent right before the
    /// timeline that follows, which says afresh whether the start is loaded: a
    /// `Timeline` alone only ever adds to that, and the start loaded before is not.
    TimelineReset {
        room_id: String,
        generation: u64,
    },
    /// A request for older messages finished.
    Paginated {
        generation: u64,
        reached_start: bool,
    },
    /// A request for older messages (or, with `newer`, for newer ones of a detached
    /// slice) could not be loaded (the server failed, the network did, or it took longer
    /// than its budget, or the session was starting again): not the start of the room,
    /// nor the end of the slice, so the user can ask again, and nothing asks again in a
    /// loop. The answer to that request, in place of [`Self::Paginated`] or
    /// [`Self::PaginatedForwards`].
    PaginateFailed {
        generation: u64,
        newer: bool,
    },
    /// A request for newer messages on a detached timeline finished.
    PaginatedForwards {
        generation: u64,
        reached_end: bool,
    },
    /// While viewing a detached `/context` slice, how many new messages have
    /// arrived on the live timeline meanwhile.
    DetachedNew {
        generation: u64,
        count: u32,
    },
    /// Opening an event-focused timeline failed; the previous view was kept.
    JumpFailed {
        generation: u64,
        reason: String,
    },
    /// Who else is typing in the open room.
    Typing {
        generation: u64,
        names: Vec<String>,
    },
    /// Something the user did could not be carried out.
    ActionFailed(String),
    Error(String),
    /// Outcome of [`MatrixCmd::FetchImage`]: the pixels, or a short reason for the user.
    Image {
        key: String,
        full: bool,
        result: Result<crate::images::Decoded, String>,
    },
    /// Outcome of [`MatrixCmd::FetchImage`] in the browser: verified header metadata and
    /// compressed bytes for the shell to decode via `createImageBitmap`.
    ImageBytes {
        key: String,
        full: bool,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        target: (u32, u32),
        moves: bool,
        from_full: bool,
    },
    /// Outcome of [`MatrixCmd::FetchBrowserAnim`].
    BrowserAnim {
        key: String,
        result: Result<crate::images::BrowserAnim, crate::images::BrowserAnimError>,
    },
    /// The encryption status of this device changed.
    Security(Security),
    /// A device verification moved on.
    Verification(VerifyUpdate),
    /// Outcome of [`VerifyCmd::SetUp`](crate::matrix::verify::VerifyCmd::SetUp).
    CrossSigningSetUp(SetUpOutcome),
    /// The spaces the user is in, with the rooms in each. Replaces the previous list.
    Spaces(Vec<SpaceSummary>),
    /// A message the account's notification rules consider worth a notification.
    Notice(Notice),
    /// One that came before it was known what the rules make of it, so that this is told
    /// some time after the message. The room's count may have told of it meanwhile.
    LateNotice(Notice),
    /// A notifying message or invite arrived for this room, but was suppressed because
    /// its sender or inviter is on the ignored list. Keeps count-based notification
    /// fallbacks from firing a generic "New message" toast for it.
    SuppressedNotice {
        room_id: String,
    },
    /// The user clicked the desktop notification shown for this room. Comes from the
    /// notification service, not from the worker.
    NoticeClicked {
        room_id: String,
        /// For a reminder's notification: the message it was for, and its thread.
        event: Option<(String, Option<String>)>,
    },
    /// Outcome of [`MatrixCmd::SaveFile`]: where the file is now (a path on disk, or
    /// bytes for a browser download), or what went wrong.
    FileSaved {
        key: String,
        open: bool,
        result: Result<crate::files::Saved, String>,
    },
    /// Outcome of [`MatrixCmd::FetchAudio`]: the private copy to play (removed when
    /// dropped) or, for the browser, its bytes; or a short reason for the user.
    AudioFetched {
        id: u64,
        result: Result<crate::audio::Fetched, String>,
    },
    /// Outcome of [`MatrixCmd::FetchVideo`]: the decrypted file for the browser `<video>`
    /// overlay, or a bounded [`crate::video::FetchError`].
    VideoFetched {
        id: u64,
        result: Result<crate::files::Content, crate::video::FetchError>,
    },
    /// Outcome of [`MatrixCmd::FetchSpeech`]: the private copy to transcribe (removed
    /// when dropped), or a short reason for the user.
    SpeechFetched {
        id: u64,
        result: Result<crate::audio::TempAudio, String>,
    },
    /// Outcome of [`MatrixCmd::LinkPreview`]: what the server said about the address
    /// (`None`: nothing, for whatever reason).
    LinkPreview {
        url: String,
        result: Option<crate::previews::Raw>,
    },
    /// Outcome of [`MatrixCmd::FetchAvatar`].
    Avatar {
        url: String,
        result: Result<crate::images::Decoded, String>,
    },
    /// Outcome of [`MatrixCmd::FetchAvatar`] on the browser: header-verified compressed
    /// bytes handed straight to the browser's native `<img>` / `createImageBitmap`
    /// decoder so no Rust image pixel decoder ever runs on untrusted avatars in wasm.
    AvatarBytes {
        url: String,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    },
    /// Outcome of [`MatrixCmd::FetchEmotePicture`].
    EmotePicture {
        url: String,
        result: Result<crate::images::Decoded, String>,
    },
    /// Outcome of [`MatrixCmd::FetchAnimation`].
    Animation {
        key: String,
        viewer: bool,
        job: crate::images::Job,
        result: Result<Box<crate::images::Animation>, crate::images::Refused>,
    },
    /// Outcome of [`MatrixCmd::FetchEmotePicture`] on the browser: header-verified
    /// compressed bytes handed straight to the browser's native `<img>` decoder so no
    /// Rust image pixel decoder ever runs on untrusted custom emoji in wasm.
    EmoteBytes {
        url: String,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    },
    /// The largest file the server accepts, in bytes.
    UploadLimit(u64),
    /// The first file of a [`MatrixCmd::SendFiles`] could not be sent, so none was:
    /// the caption and the reply belong to that one. Carries the reason.
    FilesNotSent {
        send: u64,
        reason: String,
    },
    /// How it went with one file of a [`MatrixCmd::SendFiles`], the one at `at` in the order
    /// they were given: it is in the send queue, and which message it is in the timeline, which
    /// shows it a moment before this or after it; or it cannot be sent, and the reason names
    /// it. The others go on, and the answer to the whole comes after this. The first that
    /// cannot be sent is told by [`MatrixEvent::FilesNotSent`] instead.
    FileOfSend {
        send: u64,
        at: usize,
        result: Result<ItemRef, String>,
    },
    /// The answer to [`MatrixCmd::TakeFileOut`]. `taken`: the file does not go; nothing is said of
    /// it any more, also if that is asked again, and nothing of its send if none is left. Otherwise
    /// it is being written into the send queue, or is there, or its send has ended and is answered
    /// in a moment.
    FileTakenOut {
        send: u64,
        at: usize,
        taken: bool,
    },
    /// The files of a [`MatrixCmd::SendFiles`] were read and handed to the send queue,
    /// which keeps its own copy (a later file that could not be was told of by
    /// [`MatrixEvent::FileOfSend`]): none of them is needed on disk any more. Every
    /// `SendFiles` is answered by
    /// this, by [`MatrixEvent::FilesNotSent`], by [`MatrixEvent::FilesPartlySent`] or by
    /// [`MatrixEvent::FilesUnsure`].
    FilesSent(u64),
    /// A [`MatrixCmd::SendFiles`] stopped part-way (the session ended) after its first
    /// file, with the caption and the reply, was in the send queue: what is there goes
    /// out, and the files from `from` on (in the order they were given) were not sent.
    /// Carries the reason.
    FilesPartlySent {
        send: u64,
        from: usize,
        reason: String,
    },
    /// The message of a [`MatrixCmd::Send`] (by its number) is in the send queue, which
    /// keeps it across a restart: its text is no draft any more.
    TextQueued(u64),
    /// The message of a [`MatrixCmd::Send`] never reached the send queue (no timeline,
    /// the message replied to could not be fetched, the store refused it, no session):
    /// nothing was sent, and its text goes back to its conversation. Carries the reason.
    TextNotSent {
        send: u64,
        reason: String,
    },
    /// The session ended while the message of a [`MatrixCmd::Send`] was being put into the send
    /// queue, and that took too long to wait for: it may go out with the next session. Its text
    /// goes back to its conversation all the same.
    TextUnsure(u64),
    /// The change of a [`MatrixCmd::Edit`] (by its number) is in the send queue.
    EditQueued(u64),
    /// It is noted beside the send queue, as its message was just being sent. The store has it, but
    /// the SDK may still drop it. [`Self::EditQueued`], [`Self::EditNotSent`] or
    /// [`Self::EditUnsure`] follows. If the session ends before that is known, the next one can be asked
    /// with a [`MatrixCmd::WatchEdits`].
    EditNoted(NotedEdit),
    /// It was not sent, and why: what was written goes back, as a change of that message.
    EditNotSent {
        send: u64,
        reason: String,
    },
    /// The session ended while it was being put into the send queue: it may go out all the same.
    EditUnsure(u64),
    /// The deletion of a [`MatrixCmd::Redact`] is not in the send queue, and the message still there. An
    /// [`Self::ActionFailed`] says why, unless the session ended.
    NotDeleted(ItemRef),
    /// A message of ours, known by its `number` in the send queue until then, is with the server,
    /// which calls it `event_id`.
    MessageWent {
        number: String,
        event_id: String,
    },
    /// Messages of ours that a timeline shows by what the server calls them, each once: the number
    /// it had in the send queue, and that id. [`Self::MessageWent`] was not said of all of them.
    MessagesFound(Vec<(String, String)>),
    /// As [`Self::TextUnsure`], for a [`MatrixCmd::SendFiles`]: its file at `from`, counted from the
    /// first, was being put into the send queue. Those before it are there, and those after it are not.
    FilesUnsure {
        send: u64,
        from: usize,
    },
    /// The session ended before something was in the send queue that has no text to go back to a
    /// conversation (a vote, say), and this says so. What failed for another reason is an
    /// [`Self::ActionFailed`].
    NotSent(String),
    /// As [`Self::TextUnsure`], for something that has no text to go back to a conversation:
    /// `your vote`, say.
    AloneUnsure(&'static str),
    /// What was sent in a room waits for longer than a moment before it is in the send queue,
    /// and for what; or (`None`) no longer. The last one counts.
    SendsWait {
        room_id: String,
        waiting: Option<Waiting>,
    },
    /// Why nothing goes out of the send queue of a room, or (`None`) that this is over. The last one
    /// counts.
    QueueWaits {
        room_id: String,
        held_up: Option<HeldUp>,
    },
    /// How a [`MatrixCmd::BigUpload`] goes.
    BigUpload(BigUploadUpdate),
    /// At the start of a session: big uploads that were under way when the last page of
    /// this login stopped (closed, killed, or its session ended), and so were never
    /// sent, and how many more were (past those noted). Told once.
    BigUploadsInterrupted {
        uploads: Vec<Interrupted>,
        more: usize,
    },
    /// What waited to be sent when an earlier session ended for good
    /// ([`waited`](crate::matrix::waited)). Either this or [`Self::NothingWaited`] follows
    /// [`Self::CaughtUp`], after up to 20 seconds if the server has to be asked for its rooms.
    Waited(Waited),
    /// The store has nothing to tell of an earlier session.
    NothingWaited,
    /// Joined members and `@room` permission for a room, used for `@` completions.
    /// The members come in the order of their names (see `App::on_room_members`).
    RoomMembers {
        room_id: String,
        members: Vec<crate::complete::Member>,
        can_mention_room: bool,
    },
    /// An answer to a [`MatrixCmd::Manage`].
    Manage(ManageEvent),
    /// The current session suffered a soft logout; ask the user to re-authenticate to keep
    /// the existing device and local encrypted store.
    NeedReauth {
        target: ReauthTarget,
        reason: String,
    },
    /// How far the fetch of older messages for search has got (see
    /// [`MatrixCmd::SearchHistory`]).
    SearchHistory(HistoryRun),
    /// Results (partial or complete) from [`MatrixCmd::SearchMessages`].
    SearchResults {
        generation: u64,
        hits: Vec<SearchHit>,
        done: bool,
        note: Option<String>,
    },
    /// The draft the store holds for a room, or for the thread starting at `thread`;
    /// empty if there is none. Sent once per session, when the room or thread is
    /// opened for the first time.
    Draft {
        room_id: String,
        thread: Option<String>,
        text: String,
    },
    /// The [`MatrixCmd::SaveDraft`] with the number `save` for the room, or for the thread
    /// starting at `thread`, could not be stored: the UI keeps the text and tries again.
    DraftNotSaved {
        room_id: String,
        thread: Option<String>,
        save: u64,
    },
    /// That one is stored, on the disk.
    DraftSaved {
        room_id: String,
        thread: Option<String>,
        save: u64,
    },
    /// Current sorted list of ignored Matrix user IDs from `m.ignored_user_list`.
    IgnoredUsers(Vec<String>),
    /// Outcome of [`MatrixCmd::IgnoreUser`] or [`MatrixCmd::UnignoreUser`], by its request.
    IgnoreResult {
        request: u64,
        user_id: String,
        ignored: bool,
        result: Result<(), String>,
    },
    /// Outcome of [`MatrixCmd::ReportContent`].
    ReportResult(Result<(), String>),
    /// Outcome of [`MatrixCmd::SearchUsers`].
    UserSearchResults {
        generation: u64,
        results: Vec<UserMatch>,
        /// The server has more people who match than it gave.
        more: bool,
    },
    /// Moderation permissions for a room (sent on open and whenever power levels change).
    RoomPower {
        room_id: String,
        power: RoomPower,
    },
    /// Deduplicated bridge network names (`m.bridge` / `uk.half-shot.bridge`) for a room.
    RoomBridges {
        room_id: String,
        networks: Vec<String>,
    },
    /// Current set of pinned event IDs (`m.room.pinned_events`) in a room.
    PinnedEvents {
        room_id: String,
        ids: Vec<String>,
    },
    /// Loaded summaries for [`MatrixCmd::FetchPinned`].
    PinnedList {
        room_id: String,
        items: Vec<PinnedMessage>,
        error: Option<String>,
    },
    /// Outcome of [`MatrixCmd::Forward`].
    ForwardResult {
        to_room_id: String,
        to_room_name: String,
        result: Result<(), String>,
    },
    /// Something that goes past the send queue went, or it did not. If it is `open` still, a second
    /// try needs its number. The words for the user come after this.
    TryEnded {
        attempt: Attempt,
        open: bool,
    },
    /// An answer to a [`MatrixCmd::Devices`], or news for the sessions popup.
    Devices(DevicesEvent),
    /// An answer to a [`MatrixCmd::Keywords`], or the list for the keywords popup.
    Keywords(KeywordsEvent),
    /// An answer to a [`MatrixCmd::Push`].
    Push(PushEvent),
    /// An answer to a [`MatrixCmd::Identity`], or the list for the watched room.
    Identity(IdentityEvent),
    /// An answer to a [`MatrixCmd::Saved`].
    Saved(SavedEvent),
    /// Outcome of [`MatrixCmd::RetryDecryption`]: whether the message can be read
    /// now, or what went wrong.
    DecryptionRetried {
        room_id: String,
        event_id: String,
        result: Result<Retried, String>,
    },
    /// Synced profile of the logged-in account.
    OwnProfile(OwnProfile),
    /// Outcome of an own-profile mutation command.
    OwnProfileResult {
        what: OwnProfileAction,
        result: Result<(), String>,
    },
    /// Outcome of [`MatrixCmd::FetchSource`].
    Source {
        request: u64,
        result: Result<Box<EventSource>, String>,
    },
    /// Outcome of [`MatrixCmd::FetchEditHistory`].
    EditHistory {
        request: u64,
        result: Result<EditHistory, String>,
    },
    /// Outcome of [`MatrixCmd::FetchUserProfile`].
    UserProfile {
        request: u64,
        result: Result<Box<UserProfile>, String>,
    },
    /// Outcome of [`MatrixCmd::SearchDirectory`] or [`MatrixCmd::DirectoryNextPage`].
    DirectoryResults(DirectoryPage),
    /// Error from [`MatrixCmd::SearchDirectory`] or [`MatrixCmd::DirectoryNextPage`].
    DirectoryError {
        generation: u64,
        message: String,
    },
    /// Session-cached MSC2545 / Matrix 1.19 custom emoji and sticker packs: the
    /// account's, and those of `room_id` (the room they were loaded for, which the UI
    /// may have left by the time they arrive).
    EmotePacks {
        room_id: Option<String>,
        catalog: EmoteCatalog,
    },
    /// Outcome of [`MatrixCmd::SetImagePackEnabledGlobally`].
    ImagePackGlobalResult {
        room_id: String,
        state_key: String,
        enabled: bool,
        result: Result<(), String>,
    },
    /// A page of [`MatrixCmd::ListThreads`].
    Threads(ThreadPage),
    /// [`MatrixCmd::ListThreads`] got no answer: the server has no thread list, or
    /// could not give it. `why` stands after "Could not …: ".
    ThreadsFailed {
        room_id: String,
        generation: u64,
        why: String,
    },
    /// An answer to a [`MatrixCmd::Agent`], or news of a room that is watched.
    #[cfg(not(target_family = "wasm"))]
    Agent(AgentEvent),
    /// An answer to a [`MatrixCmd::Collect`], or how far it is.
    Collect(CollectEvent),
    /// The sizes of the stores, for [`MatrixCmd::MeasureStores`] of `generation`; `None`
    /// if they could not be read.
    DoctorStoreSizes {
        generation: u64,
        sizes: Option<crate::doctor::StoreSizes>,
    },
    /// What the cached media comes to, for [`MatrixCmd::MeasureStores`] of `generation`;
    /// `None` if it could not be measured.
    DoctorMediaMetrics {
        generation: u64,
        metrics: Option<crate::doctor::MediaCacheMetrics>,
    },
    /// An incoming call (`m.rtc.notification`) arrived while caught up.
    CallRinging(RingingCall),
    /// Another device declined the ringing `m.rtc.notification` event.
    CallStoppedRinging {
        room_id: String,
        event_id: String,
    },
    /// Outcome of [`MatrixCmd::DeclineCall`].
    CallDeclineResult {
        room_id: String,
        event_id: String,
        result: Result<(), String>,
    },
    /// Outcome of [`MatrixCmd::OpenCallLink`]: verified `https://matrix.to/#/...` permalink.
    CallLink {
        room_id: String,
        result: Result<String, String>,
    },
    /// Outcome of [`MatrixCmd::EventByTimestamp`]: the first event ID at or after the requested timestamp.
    DateEvent {
        request: u64,
        room_id: String,
        result: Result<String, DateJumpError>,
    },
    /// The background Matrix worker task panicked and unwound; its event channel closes
    /// right after this. On unwind [`SyncStopGuard`](crate::matrix::sync_start_stop::SyncStopGuard)
    /// triggers an asynchronous `SyncService::stop()`; callers must fence any respawn against
    /// [`ActiveClientSlot`](crate::matrix::ActiveClientSlot) so a second `Client` is never opened
    /// while the previous `Client` and its SQLite stores are still shutting down.
    WorkerCrashed,
    /// The worker's session unwinds from a panic: sent as its timelines, which hold all
    /// the work that owes an answer, are dropped, before that work answers. What follows
    /// until [`Self::WorkerCrashed`] are those answers. The app leaves them to the crash's
    /// rescue, which gives every message back at once, oldest on top, and the files that
    /// were not sent.
    WorkerCrashing,
    /// The worker refused to open a second `Client` after a session error because the
    /// previous `Client` did not drop within the drop fence. The shell
    /// transitions directly to `Stopped` with a single consistent manual-restart message.
    WorkerNeedsRestart,
    /// `run_session` failed and entered its 5-second retry backoff; the worker cannot
    /// accept room mutations until the next [`Self::LoggedIn`] arrives.
    SessionRestarting,
}

/// Hand-written so that no message text, no error text (it can name rooms, people
/// and servers) and no id of a room, an event or a user ends up in a log.
impl std::fmt::Debug for MatrixEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl MatrixEvent {
    /// Like `Debug`, with the ids of rooms, events and users and the texts of errors,
    /// for tests to tell events apart.
    #[cfg(test)]
    pub fn describe(&self) -> String {
        self.shown(true)
    }

    /// `full`: with ids and error texts, which only tests may ask for.
    pub(in crate::matrix) fn shown(&self, full: bool) -> String {
        let id = |id: &str| full.then(|| id.to_owned());
        let text = |text: &str| full.then(|| text.to_owned());
        let ok = |ok: bool| Some(format!("ok: {ok}"));
        let generation = |generation: &u64| Some(format!("generation {generation}"));
        let (name, parts): (&str, Vec<Option<String>>) = match self {
            Self::NeedLogin { reason } => (
                "NeedLogin",
                vec![Some(if full {
                    format!("{reason:?}")
                } else {
                    format!("reason: {}", reason.is_some())
                })],
            ),
            Self::Blocked { hold, reason } => {
                ("Blocked", vec![Some(format!("{hold:?}")), text(reason)])
            }
            Self::LoginFailed(error) => ("LoginFailed", vec![text(error)]),
            Self::LoginTooLateToStop => ("LoginTooLateToStop", vec![]),
            Self::SessionSaved(saved) => ("SessionSaved", vec![Some(saved.to_string())]),
            Self::BrowserLoginUrl(_) => ("BrowserLoginUrl", vec![]),
            // Not in `describe` either: a code is as good as a password.
            Self::LoginQr { request, step } => (
                "LoginQr",
                vec![Some(request.to_string()), Some(format!("{step:?}"))],
            ),
            Self::BrowserLoginBack { homeserver, again } => (
                "BrowserLoginBack",
                vec![
                    Some(format!("homeserver: {}", homeserver.is_some())),
                    Some(format!("again: {again}")),
                ],
            ),
            Self::NewLogin => ("NewLogin", vec![]),
            Self::LoggedIn { user_id } => ("LoggedIn", vec![id(user_id)]),
            Self::EarlierStores(count) => ("EarlierStores", vec![Some(count.to_string())]),
            // (That something waits is no secret; what does is never told.)
            Self::Queued { queued, .. } => ("Queued", vec![Some(format!("{queued:?}"))]),
            Self::LoggedOut => ("LoggedOut", vec![]),
            Self::WorkerCrashed => ("WorkerCrashed", vec![]),
            Self::WorkerCrashing => ("WorkerCrashing", vec![]),
            Self::WorkerNeedsRestart => ("WorkerNeedsRestart", vec![]),
            Self::SessionRestarting => ("SessionRestarting", vec![]),
            Self::Sync(status) => ("Sync", vec![Some(format!("{status:?}"))]),
            Self::SyncTrouble(trouble) => ("SyncTrouble", vec![Some(format!("{trouble:?}"))]),
            Self::CaughtUp => ("CaughtUp", vec![]),
            Self::Rooms(rooms) => ("Rooms", vec![Some(rooms.len().to_string())]),
            Self::Recovery(status) => ("Recovery", vec![Some(format!("{status:?}"))]),
            Self::RecoverResult(result) => ("RecoverResult", vec![ok(result.is_ok())]),
            Self::Timeline {
                room_id,
                generation: g,
                messages,
                reached_start,
                detached,
            } => (
                "Timeline",
                vec![
                    id(room_id),
                    generation(g),
                    Some(format!("{} messages", messages.len())),
                    Some(format!("start: {reached_start}")),
                    Some(format!("detached: {}", detached.is_some())),
                ],
            ),
            Self::TimelineReset {
                room_id,
                generation: g,
            } => ("TimelineReset", vec![id(room_id), generation(g)]),
            Self::Paginated {
                generation: g,
                reached_start,
            } => (
                "Paginated",
                vec![generation(g), Some(format!("start: {reached_start}"))],
            ),
            Self::PaginateFailed {
                generation: g,
                newer,
            } => (
                "PaginateFailed",
                vec![generation(g), newer.then(|| "newer".to_owned())],
            ),
            Self::PaginatedForwards {
                generation: g,
                reached_end,
            } => (
                "PaginatedForwards",
                vec![generation(g), Some(format!("end: {reached_end}"))],
            ),
            Self::DetachedNew {
                generation: g,
                count,
            } => (
                "DetachedNew",
                vec![generation(g), Some(format!("count: {count}"))],
            ),
            Self::JumpFailed {
                generation: g,
                reason,
            } => ("JumpFailed", vec![generation(g), text(reason)]),
            Self::Typing {
                generation: g,
                names,
            } => ("Typing", vec![generation(g), Some(names.len().to_string())]),
            Self::ActionFailed(error) => ("ActionFailed", vec![text(error)]),
            Self::Error(error) => ("Error", vec![text(error)]),
            Self::Image {
                full: whole,
                result,
                ..
            } => (
                "Image",
                vec![Some(format!("full: {whole}")), ok(result.is_ok())],
            ),
            Self::ImageBytes {
                full,
                bytes,
                original,
                target,
                moves,
                from_full,
                ..
            } => (
                "ImageBytes",
                vec![
                    Some(format!("full: {full}")),
                    Some(format!("bytes_len: {}", bytes.len())),
                    Some(format!("original: {}x{}", original.0, original.1)),
                    Some(format!("target: {}x{}", target.0, target.1)),
                    Some(format!("moves: {moves}")),
                    Some(format!("from_full: {from_full}")),
                ],
            ),
            Self::BrowserAnim { result, .. } => ("BrowserAnim", vec![Some(format!("{result:?}"))]),
            Self::Avatar { result, .. } => ("Avatar", vec![ok(result.is_ok())]),
            Self::AvatarBytes {
                bytes,
                mime,
                original,
                ..
            } => (
                "AvatarBytes",
                vec![
                    Some(format!("bytes_len: {}", bytes.len())),
                    Some(format!("mime: {mime}")),
                    Some(format!("original: {}x{}", original.0, original.1)),
                ],
            ),
            Self::EmotePicture { result, .. } => ("EmotePicture", vec![ok(result.is_ok())]),
            // Why not, or how many frames: numbers and our own words.
            Self::Animation { result, .. } => ("Animation", vec![Some(format!("{result:?}"))]),
            Self::EmoteBytes {
                bytes,
                mime,
                original,
                ..
            } => (
                "EmoteBytes",
                vec![
                    Some(format!("bytes_len: {}", bytes.len())),
                    Some(format!("mime: {mime}")),
                    Some(format!("original: {}x{}", original.0, original.1)),
                ],
            ),
            Self::LinkPreview { result, .. } => (
                "LinkPreview",
                vec![Some(format!("found: {}", result.is_some()))],
            ),
            Self::Security(security) => ("Security", vec![Some(format!("{security:?}"))]),
            Self::Verification(update) => (
                "Verification",
                vec![
                    Some(update.flow.to_string()),
                    Some(format!("{:?}", update.stage)),
                ],
            ),
            Self::CrossSigningSetUp(result) => {
                ("CrossSigningSetUp", vec![Some(format!("{result:?}"))])
            }
            Self::Spaces(spaces) => ("Spaces", vec![Some(spaces.len().to_string())]),
            Self::Notice(notice) => return format!("{notice:?}"),
            Self::LateNotice(notice) => return format!("Late{notice:?}"),
            Self::SuppressedNotice { room_id } => ("SuppressedNotice", vec![id(room_id)]),
            Self::NoticeClicked { room_id, .. } => ("NoticeClicked", vec![id(room_id)]),
            Self::FileSaved { result, .. } => ("FileSaved", vec![ok(result.is_ok())]),
            Self::AudioFetched { id, result } => (
                "AudioFetched",
                vec![Some(format!("sound {id}")), ok(result.is_ok())],
            ),
            Self::VideoFetched { id, result } => (
                "VideoFetched",
                vec![Some(format!("video {id}")), ok(result.is_ok())],
            ),
            Self::SpeechFetched { id, result } => (
                "SpeechFetched",
                vec![Some(format!("run {id}")), ok(result.is_ok())],
            ),
            Self::UploadLimit(bytes) => ("UploadLimit", vec![Some(bytes.to_string())]),
            // The reason names a file.
            Self::FilesNotSent { .. } => ("FilesNotSent", vec![]),
            // So does this one: only whether it goes.
            Self::FileOfSend { at, result, .. } => (
                "FileOfSend",
                vec![Some(format!("file {at}")), ok(result.is_ok())],
            ),
            Self::FileTakenOut { at, taken, .. } => {
                ("FileTakenOut", vec![Some(format!("file {at}")), ok(*taken)])
            }
            Self::FilesSent(_) => ("FilesSent", vec![]),
            Self::FilesPartlySent { from, .. } => {
                ("FilesPartlySent", vec![Some(format!("from {from}"))])
            }
            Self::TextQueued(send) => ("TextQueued", vec![Some(format!("send {send}"))]),
            // The reason may be the server's words.
            Self::TextNotSent { send, reason } => (
                "TextNotSent",
                vec![Some(format!("send {send}")), text(reason)],
            ),
            Self::TextUnsure(send) => ("TextUnsure", vec![Some(format!("send {send}"))]),
            Self::EditQueued(send) => ("EditQueued", vec![Some(format!("send {send}"))]),
            Self::EditNoted(edit) => ("EditNoted", vec![Some(format!("send {}", edit.send))]),
            Self::EditNotSent { send, reason } => (
                "EditNotSent",
                vec![Some(format!("send {send}")), text(reason)],
            ),
            Self::EditUnsure(send) => ("EditUnsure", vec![Some(format!("send {send}"))]),
            // (Its `Debug` has no id.)
            Self::NotDeleted(item) => ("NotDeleted", vec![Some(format!("{item:?}"))]),
            Self::MessageWent { number, event_id } => {
                ("MessageWent", vec![id(number), id(event_id)])
            }
            Self::MessagesFound(found) => (
                "MessagesFound",
                vec![Some(format!("{} messages", found.len()))],
            ),
            Self::FilesUnsure { from, .. } => ("FilesUnsure", vec![Some(format!("from {from}"))]),
            Self::NotSent(said) => ("NotSent", vec![text(said)]),
            Self::AloneUnsure(what) => ("AloneUnsure", vec![Some((*what).to_owned())]),
            Self::SendsWait { room_id, waiting } => {
                ("SendsWait", vec![id(room_id), Some(format!("{waiting:?}"))])
            }
            Self::QueueWaits { room_id, held_up } => (
                "QueueWaits",
                vec![id(room_id), Some(format!("{held_up:?}"))],
            ),
            // A failure's reason may be the server's words: its `Debug` leaves it out.
            Self::BigUpload(update) => ("BigUpload", vec![Some(format!("{update:?}"))]),
            // The rooms and the names are the user's.
            Self::BigUploadsInterrupted { uploads, more } => (
                "BigUploadsInterrupted",
                vec![Some(format!(
                    "{} uploads",
                    uploads.len().saturating_add(*more)
                ))],
            ),
            // Neither the rooms nor how much it was.
            Self::Waited(_) => ("Waited", vec![]),
            Self::NothingWaited => ("NothingWaited", vec![]),
            Self::DraftsCameBack { .. } => ("DraftsCameBack", vec![]),
            Self::DraftsKept { places, .. } => {
                ("DraftsKept", vec![Some(format!("{} places", places.len()))])
            }
            // Member display names and user ids are omitted from the log.
            Self::RoomMembers {
                room_id,
                members,
                can_mention_room,
            } => (
                "RoomMembers",
                vec![
                    id(room_id),
                    Some(format!("{} members", members.len())),
                    Some(format!("room_mention: {can_mention_room}")),
                ],
            ),
            Self::Manage(event) => ("Manage", vec![Some(format!("{event:?}"))]),
            Self::NeedReauth { target, .. } => (
                "NeedReauth",
                vec![full.then(|| format!("{} dev={}", target.user_id, target.device_id))],
            ),
            // A date and a state: nothing private.
            Self::SearchHistory(run) => ("SearchHistory", vec![Some(format!("{run:?}"))]),
            Self::SearchResults {
                generation: g,
                hits,
                done,
                note,
            } => (
                "SearchResults",
                vec![
                    generation(g),
                    Some(format!("{} hits", hits.len())),
                    Some(format!("done: {done}")),
                    Some(format!("note: {}", note.is_some())),
                ],
            ),
            // A draft is message text.
            Self::Draft {
                room_id,
                thread,
                text,
            } => (
                "Draft",
                vec![
                    id(room_id),
                    match thread {
                        Some(root) => id(root).or_else(|| Some("in a thread".to_owned())),
                        None => None,
                    },
                    Some(format!("{} bytes", text.len())),
                ],
            ),
            Self::DraftNotSaved {
                room_id, thread, ..
            } => (
                "DraftNotSaved",
                vec![
                    id(room_id),
                    match thread {
                        Some(root) => id(root).or_else(|| Some("in a thread".to_owned())),
                        None => None,
                    },
                ],
            ),
            Self::DraftSaved {
                room_id, thread, ..
            } => (
                "DraftSaved",
                vec![
                    id(room_id),
                    match thread {
                        Some(root) => id(root).or_else(|| Some("in a thread".to_owned())),
                        None => None,
                    },
                ],
            ),
            Self::IgnoredUsers(users) => ("IgnoredUsers", vec![Some(users.len().to_string())]),
            Self::IgnoreResult {
                ignored, result, ..
            } => (
                "IgnoreResult",
                vec![Some(format!("ignored: {ignored}")), ok(result.is_ok())],
            ),
            Self::ReportResult(result) => ("ReportResult", vec![ok(result.is_ok())]),
            Self::UserSearchResults {
                generation: g,
                results,
                more,
            } => (
                "UserSearchResults",
                vec![
                    generation(g),
                    Some(format!("{} results", results.len())),
                    Some(format!("more: {more}")),
                ],
            ),
            Self::RoomPower { room_id, power } => {
                ("RoomPower", vec![id(room_id), Some(format!("{power:?}"))])
            }
            Self::RoomBridges { room_id, networks } => (
                "RoomBridges",
                vec![id(room_id), Some(format!("{} bridges", networks.len()))],
            ),
            Self::PinnedEvents { room_id, ids } => (
                "PinnedEvents",
                vec![id(room_id), Some(format!("{} pinned", ids.len()))],
            ),
            Self::PinnedList {
                room_id,
                items,
                error,
            } => (
                "PinnedList",
                vec![
                    id(room_id),
                    Some(format!("{} items", items.len())),
                    Some(format!("err: {}", error.is_some())),
                ],
            ),
            Self::ForwardResult {
                to_room_id, result, ..
            } => ("ForwardResult", vec![id(to_room_id), ok(result.is_ok())]),
            Self::TryEnded { attempt, open } => (
                "TryEnded",
                vec![
                    Some(format!("{attempt:?}")),
                    open.then(|| "open".to_owned()),
                ],
            ),
            Self::Devices(event) => ("Devices", vec![Some(format!("{event:?}"))]),
            Self::Keywords(event) => ("Keywords", vec![Some(format!("{event:?}"))]),
            Self::Push(event) => ("Push", vec![Some(format!("{event:?}"))]),
            Self::Identity(event) => ("Identity", vec![Some(format!("{event:?}"))]),
            Self::Saved(event) => ("Saved", vec![Some(format!("{event:?}"))]),
            Self::DecryptionRetried {
                room_id, result, ..
            } => (
                "DecryptionRetried",
                vec![id(room_id), Some(format!("{:?}", result.as_ref().ok()))],
            ),
            Self::OwnProfile(profile) => ("OwnProfile", vec![Some(format!("{profile:?}"))]),
            Self::OwnProfileResult { what, result } => (
                "OwnProfileResult",
                vec![Some(format!("{what:?}")), ok(result.is_ok())],
            ),
            Self::Source { request, result } => (
                "Source",
                vec![Some(format!("request {request}")), ok(result.is_ok())],
            ),
            Self::EditHistory { request, result } => (
                "EditHistory",
                vec![
                    Some(format!("request {request}")),
                    match result {
                        Ok(history) => Some(format!("{history:?}")),
                        Err(_) => Some("Err".to_owned()),
                    },
                ],
            ),
            Self::UserProfile { request, result } => (
                "UserProfile",
                vec![Some(format!("request {request}")), ok(result.is_ok())],
            ),
            Self::DirectoryResults(page) => ("DirectoryResults", vec![Some(format!("{page:?}"))]),
            Self::DirectoryError { generation: g, .. } => ("DirectoryError", vec![generation(g)]),
            Self::EmotePacks { room_id, catalog } => (
                "EmotePacks",
                vec![
                    match room_id {
                        Some(room_id) => id(room_id),
                        None => Some("no room".to_owned()),
                    },
                    Some(format!("{catalog:?}")),
                ],
            ),
            Self::ImagePackGlobalResult {
                room_id,
                enabled,
                result,
                ..
            } => (
                "ImagePackGlobalResult",
                vec![id(room_id), Some(enabled.to_string()), ok(result.is_ok())],
            ),
            Self::Threads(page) => ("Threads", vec![Some(format!("{page:?}"))]),
            Self::ThreadsFailed { generation: g, .. } => ("ThreadsFailed", vec![generation(g)]),
            // The inner event prints no room, no message and no reason.
            #[cfg(not(target_family = "wasm"))]
            Self::Agent(event) => ("Agent", vec![Some(event.shown(full))]),
            Self::Collect(event) => ("Collect", vec![Some(event.shown(full))]),
            // Sizes and counts only.
            Self::DoctorStoreSizes {
                generation: g,
                sizes,
            } => ("DoctorStoreSizes", vec![generation(g), ok(sizes.is_some())]),
            Self::DoctorMediaMetrics {
                generation: g,
                metrics,
            } => (
                "DoctorMediaMetrics",
                vec![generation(g), ok(metrics.is_some())],
            ),
            Self::CallRinging(call) => ("CallRinging", vec![id(&call.room_id)]),
            Self::CallStoppedRinging { room_id, .. } => ("CallStoppedRinging", vec![id(room_id)]),
            Self::CallDeclineResult {
                room_id, result, ..
            } => ("CallDeclineResult", vec![id(room_id), ok(result.is_ok())]),
            Self::CallLink { room_id, result } => {
                ("CallLink", vec![id(room_id), ok(result.is_ok())])
            }
            Self::DateEvent {
                request,
                room_id,
                result,
            } => (
                "DateEvent",
                vec![
                    Some(format!("request {request}")),
                    id(room_id),
                    ok(result.is_ok()),
                ],
            ),
        };
        crate::logsafe::shape(name, parts)
    }
}
