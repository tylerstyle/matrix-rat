//! What the app can ask of the worker: [`MatrixCmd`], and what of a command may stand in the log
//! (its name and sizes, never what somebody wrote, nor an id).
//!
//! `matrix/home.rs` says which part of the worker handles each command.

#[cfg(doc)]
use super::MatrixEvent;
use super::Secret;
use crate::format::Outgoing;
#[cfg(not(target_family = "wasm"))]
use crate::matrix::agent::AgentCmd;
use crate::matrix::big_upload::BigUploadCmd;
use crate::matrix::collect::CollectCmd;
use crate::matrix::devices::DevicesCmd;
use crate::matrix::drafts::last::LastDraft;
use crate::matrix::identity::IdentityCmd;
use crate::matrix::keywords::KeywordsCmd;
use crate::matrix::manage::ManageCmd;
use crate::matrix::push::PushCmd;
use crate::matrix::rooms::noted::NotedEdit;
use crate::matrix::saved::SavedCmd;
use crate::matrix::upload::OutgoingFile;
use crate::matrix::verify::VerifyCmd;
use crate::matrix::waited::Unsent;
use crate::model::ItemRef;
use crate::picture_metadata::Metadata;

pub enum MatrixCmd {
    LoginPassword {
        homeserver: String,
        username: String,
        password: Secret,
    },
    /// Log in through the homeserver's web page (OAuth 2.0).
    LoginBrowser {
        homeserver: String,
    },
    /// Log in with a code that a device already logged in scans. Each step is told by
    /// [`MatrixEvent::LoginQr`]; [`Self::CancelLogin`] stops it, which is told too, once
    /// nothing of it is left.
    LoginQr {
        request: u64,
        homeserver: String,
    },
    /// The two digits the device shows that scanned the code of the login `request`.
    LoginQrDigits {
        request: u64,
        #[cfg_attr(
            target_family = "wasm",
            expect(
                dead_code,
                reason = "only the login by a code reads them, which the browser has not"
            )
        )]
        digits: u8,
    },
    CancelLogin,
    /// "Try again" on the login screen of a start that could not open the saved
    /// session ([`MatrixEvent::Blocked`]): the restore runs again.
    RetryRestore,
    Recover {
        key: Secret,
    },
    /// Start delivering this room's timeline. `generation` comes back with every
    /// update so the UI can drop ones that belong to an earlier open.
    OpenRoom {
        room_id: String,
        generation: u64,
    },
    /// Stop delivering the timeline that was asked for last (see
    /// [`MatrixCmd::OpenRoom`]): the UI shows no room any more.
    CloseRoom,
    /// Open a room (or thread) focused around a specific event id via `/context` when
    /// it is not already in a live timeline. Answered with [`MatrixEvent::Timeline`] for
    /// `generation`, or [`MatrixEvent::JumpFailed`] if unavailable.
    OpenEvent {
        room_id: String,
        event_id: String,
        thread_root: Option<String>,
        generation: u64,
    },
    /// Abort an [`MatrixCmd::OpenEvent`] for `generation`. If it is still pending, the
    /// active timeline is left untouched; if the worker already switched to it, the view
    /// that was streaming before the jump is restored under its original generation.
    CancelOpenEvent {
        generation: u64,
    },
    /// Load older messages.
    Paginate {
        room_id: String,
        generation: u64,
    },
    /// Load newer messages on an event-focused detached timeline.
    PaginateForwards {
        room_id: String,
        generation: u64,
    },
    /// A new message (or a reply). Answered with [`MatrixEvent::TextQueued`] once the
    /// send queue holds it, with [`MatrixEvent::TextNotSent`] if it never got there, or with
    /// [`MatrixEvent::TextUnsure`] if that is not known: until then its text is still the
    /// draft of its conversation.
    Send {
        /// The app's number for this send; the answer carries it.
        send: u64,
        room_id: String,
        message: Outgoing,
        /// Event id of the message being replied to.
        reply_to: Option<String>,
    },
    /// A change of a message of ours. Answered as a [`MatrixCmd::Send`] is, with
    /// [`MatrixEvent::EditQueued`], [`MatrixEvent::EditNotSent`] or [`MatrixEvent::EditUnsure`],
    /// maybe with a [`MatrixEvent::EditNoted`] before it. (If the session ends after that one, the app
    /// asks again with a [`MatrixCmd::WatchEdits`].)
    Edit {
        /// The app's number for this change, among those of its messages.
        send: u64,
        room_id: String,
        item: ItemRef,
        message: Outgoing,
    },
    /// What became of changes that were noted in a session before this one. Answered for each as a
    /// [`MatrixCmd::Edit`] is.
    WatchEdits(Vec<NotedEdit>),
    SendPoll {
        room_id: String,
        question: String,
        answers: Vec<String>,
        disclosed: bool,
        max_selections: u32,
    },
    EditPoll {
        room_id: String,
        item: ItemRef,
        question: String,
        answers: Vec<String>,
        disclosed: bool,
        max_selections: u32,
    },
    VotePoll {
        room_id: String,
        poll_event_id: String,
        answers: Vec<String>,
    },
    EndPoll {
        room_id: String,
        poll_event_id: String,
        /// Of an earlier try that may be at the server: [`MatrixEvent::TryEnded`].
        number: Option<String>,
    },
    /// Lazily loads MSC2545 / Matrix 1.19 image packs for the session and `room_id`.
    EnsureEmotePacks {
        room_id: Option<String>,
    },
    /// Enable or disable a stable `m.room.image_pack` pack globally (`m.image_pack.rooms`).
    SetImagePackEnabledGlobally {
        room_id: String,
        state_key: String,
        enabled: bool,
    },
    /// Sends an `m.sticker` event to `room_id` (or the active thread when wrapped in `InThread`).
    SendSticker {
        room_id: String,
        name: String,
        url: String,
        dimensions: Option<(u32, u32)>,
        size: Option<u64>,
        mime: Option<String>,
    },
    ToggleReaction {
        room_id: String,
        item: ItemRef,
        key: String,
        /// For a custom emoji (`key` is its `mxc://` address): its shortcode, which goes
        /// along with a new reaction (MSC4027).
        shortcode: Option<String>,
    },
    Redact {
        room_id: String,
        item: ItemRef,
        reason: Option<String>,
    },
    /// Pin or unpin an event in a room (`m.room.pinned_events`).
    Pin {
        room_id: String,
        event_id: String,
        pinned: bool,
    },
    /// Fetch summaries for all currently pinned events in a room.
    FetchPinned {
        room_id: String,
    },
    /// Forward a message from one room into another as a standalone copy.
    Forward {
        from_room_id: String,
        event_id: String,
        to_room_id: String,
        /// Of an earlier try that may be at the server: [`MatrixEvent::TryEnded`].
        number: Option<String>,
    },
    /// Try again to send whatever of the message failed: the message itself, our edit
    /// of it, our deletion of it, our reactions to it.
    Retry {
        room_id: String,
        item: ItemRef,
    },
    /// Throw away what of a sent message could not be sent: our edit of it (its text
    /// before comes back), our deletion of it (it comes back), our reactions to it. A
    /// message of ours that failed itself is discarded with [`MatrixCmd::Redact`].
    Discard {
        room_id: String,
        item: ItemRef,
    },
    /// Tell the room whether we are typing.
    Typing {
        room_id: String,
        typing: bool,
    },
    /// Everything in the room (or, inside [`MatrixCmd::InThread`], the thread) has been
    /// read: sends the receipt and, for a room, moves the read marker (`m.fully_read`)
    /// and takes back a "marked as unread".
    MarkRead {
        room_id: String,
        /// Whether other people may see the receipt.
        public: bool,
    },
    /// Sets or takes back the "marked as unread" flag of a room (`m.marked_unread`
    /// in its account data, shared with the user's other clients).
    SetUnread {
        room_id: String,
        unread: bool,
    },
    /// [`MatrixCmd::MarkRead`] for many rooms, one after the other in the background,
    /// without keeping their timelines open.
    MarkRoomsRead {
        room_ids: Vec<String>,
        public: bool,
    },
    Join {
        room_id: String,
    },
    /// End the session on the server and go back to the login form.
    Logout,
    /// Whether the room list shows latest messages; without, they are not worked out.
    Previews(bool),
    /// Wake or restart the sync service after returning from background or offline.
    NudgeSync,
    /// [`Self::NudgeSync`] when the terminal's window has focus again after a while
    /// away: nothing says the machine slept or the network went, so a sync that runs is
    /// started again only if no answer came for longer than a long poll takes.
    NudgeSyncAfterFocus,
    /// The browser has no network (its `offline` event). That can be relied on; that it has
    /// one says nothing of the server, so there is no opposite: a [`Self::NudgeSync`] then.
    NetworkGone,
    /// Pause the sync service and send queue before the browser freezes the tab.
    PauseSync,
    /// Resume the sync service and send queue after the browser unfreezes the tab.
    ResumeSync,
    /// Stop the worker immediately without writing drafts, uploads, or tokens (used
    /// after losing `mr.worker` on freeze takeover or fatal JS trap).
    Abandon,
    Shutdown,
    /// Fetch and decode a picture; answered with [`MatrixEvent::Image`].
    FetchImage {
        key: String,
        media: Box<crate::model::MediaRef>,
        /// File size as stated by the sender.
        size: Option<u64>,
        /// The whole file, not a small version.
        full: bool,
        /// Optional device-pixel target for browser server thumbnails and
        /// `createImageBitmap` resizing (`None` uses platform defaults).
        max_pixels: Option<(u32, u32)>,
    },
    /// Device verification and cross-signing.
    Verification(VerifyCmd),
    /// Download a file and write it into a folder or return its bytes; answered with
    /// [`MatrixEvent::FileSaved`].
    SaveFile {
        file: crate::model::Attachment,
        to: crate::files::SaveTo,
        /// Open it with the desktop's program for it afterwards (terminal only; in the
        /// browser it downloads either way).
        open: bool,
        /// Browser byte cap (`Some(100 MB)` on phones, `Some(250 MB)` on desktop);
        /// `None` for terminal disk saves (or default `LARGE_FILE` in direct download
        /// tests).
        max_bytes: Option<u64>,
    },
    /// Download a voice or audio message into a private file in `dir`, to be played,
    /// in place of one that is still on its way; answered with
    /// [`MatrixEvent::AudioFetched`]. Without `dir` (the browser, which has no folders)
    /// its bytes are the answer.
    FetchAudio {
        /// The app's number for the sound.
        id: u64,
        file: crate::model::Attachment,
        dir: Option<std::path::PathBuf>,
    },
    /// Give up the download of [`MatrixCmd::FetchAudio`]; it is not answered.
    CancelAudio,
    /// Download and decrypt a video message for browser playback (at most
    /// `max_bytes`), replacing any earlier in-flight video download and skipping cache
    /// insertion so large videos are not duplicated in IndexedDB. Answered with
    /// [`MatrixEvent::VideoFetched`].
    FetchVideo {
        /// The app's number for the video overlay attempt.
        id: u64,
        file: crate::model::Attachment,
        max_bytes: u64,
    },
    /// Give up the download of [`MatrixCmd::FetchVideo`]; it is not answered.
    CancelVideo,
    /// Download a voice or audio message into a private file in `dir`, to be
    /// transcribed, under the limits of [`MatrixCmd::FetchAudio`] but beside it (what
    /// plays is left alone, and several may be on their way); answered with
    /// [`MatrixEvent::SpeechFetched`].
    FetchSpeech {
        /// The app's number for the run.
        id: u64,
        file: crate::model::Attachment,
        dir: std::path::PathBuf,
    },
    /// Give up the download of [`MatrixCmd::FetchSpeech`] with this number; it is not
    /// answered.
    CancelSpeech {
        id: u64,
    },
    /// Ask the homeserver what a web address is about; answered with
    /// [`MatrixEvent::LinkPreview`]. Only sent when the user turned link previews on.
    LinkPreview {
        url: String,
    },
    /// Fetch the small picture of a room; answered with [`MatrixEvent::Avatar`].
    FetchAvatar {
        /// Its `mxc://` address.
        url: String,
    },
    /// Fetch the picture of a custom emoji; answered with [`MatrixEvent::EmotePicture`].
    FetchEmotePicture {
        /// Its `mxc://` address.
        url: String,
    },
    /// Fetch the whole file of a picture that moves and prepare its frames for the
    /// terminal; answered with [`MatrixEvent::Animation`]. The terminal's alone.
    FetchAnimation {
        /// The key it is looked up by, as for [`MatrixCmd::FetchImage`].
        key: String,
        media: Box<crate::model::MediaRef>,
        /// File size as stated by the sender.
        size: Option<u64>,
        /// For the full-window viewer.
        viewer: bool,
        job: crate::images::Job,
    },
    /// Fetch the full file of an inline picture for the browser's animated `<img>`
    /// overlay, strictly capped by `max_bytes`; answered with [`MatrixEvent::BrowserAnim`].
    FetchBrowserAnim {
        key: String,
        media: Box<crate::model::MediaRef>,
        size: Option<u64>,
        max_bytes: u64,
    },
    /// Like [`MatrixCmd::OpenRoom`], for the thread that starts at the event `root`
    /// (which may have no replies yet).
    OpenThread {
        room_id: String,
        root: String,
        generation: u64,
    },
    /// A command about messages (send, edit, react, delete, retry, load older, mark
    /// read) that is meant for the thread starting at `root`, not for the room.
    InThread {
        root: String,
        command: Box<MatrixCmd>,
    },
    /// Send files, from disk or from memory, in order. They show up in the timeline at
    /// once and upload in the background.
    SendFiles {
        /// The app's number for this send; the answer carries it.
        send: u64,
        room_id: String,
        files: Vec<OutgoingFile>,
        /// Text that goes with the first file.
        caption: Option<Outgoing>,
        /// Event id of the message being replied to (by the first file).
        reply_to: Option<String>,
        /// Whether pictures among them go without their metadata, as the setting is when
        /// they are handed over.
        metadata: Metadata,
        /// The numbers the files are noted under as waiting their turn, behind a big
        /// upload or to be read from the disk ([`BigUploadCmd::Waiting`]), in the order of
        /// `files`; empty for files that did not wait. The worker forgets each note as its
        /// file reaches the send queue or is refused, and those left once it answers, also
        /// where the session ends first: what the app said back then would come too late.
        noted: Vec<u64>,
    },
    /// The user takes the file at `at` out of the [`MatrixCmd::SendFiles`] `send`, also while it is
    /// read or made ready: until it is written into the send queue. Answered with
    /// [`MatrixEvent::FileTakenOut`]. In the queue it is a message on its way, for
    /// [`MatrixCmd::Redact`].
    TakeFileOut {
        send: u64,
        at: usize,
    },
    /// A file larger than `files::BIG_FILE` that the browser holds: sent in slices,
    /// around the send queue (`big_upload`). In a thread when it comes in an
    /// [`MatrixCmd::InThread`].
    BigUpload(BigUploadCmd),
    /// The app has told the user what waited in earlier sessions
    /// ([`Waited`](crate::matrix::waited::Waited)).
    WaitedTold,
    /// Whether something waits to be sent, before a logout, or before the room `room_id` is left:
    /// then only there and in the older versions that are left with it. Answered with
    /// [`MatrixEvent::Queued`].
    AskQueued {
        request: u64,
        room_id: Option<String>,
    },
    /// Load joined members (once per room open) for `@` completions.
    FetchMembers {
        room_id: String,
    },
    /// Joining, creating, leaving and looking at rooms.
    Manage(ManageCmd),
    /// Re-authenticate a soft-logged-out session with a password, keeping the existing device id.
    ReauthPassword {
        password: Secret,
    },
    /// Re-authenticate a soft-logged-out session via browser, keeping the existing device id.
    ReauthBrowser,
    /// Searches indexed messages across joined rooms.
    SearchMessages {
        generation: u64,
        query: String,
    },
    /// Cancels any running global message search.
    CancelSearch,
    /// The `search_history` setting: fetch three months of every room's history for
    /// search, or stop. Answered with [`MatrixEvent::SearchHistory`] as the fetch goes.
    SearchHistory {
        enabled: bool,
    },
    /// Write the unsent text of a room to the store, to have it back after a restart
    /// (see [`MatrixEvent::Draft`]). Empty text removes what is stored. Inside
    /// [`MatrixCmd::InThread`] it is that thread's draft.
    SaveDraft {
        room_id: String,
        text: String,
        /// The UI has not been told yet what is stored there, so the user has not seen
        /// it: it stays, and `text` goes below it.
        below_stored: bool,
        /// Its number among all of them, which the answer names
        /// ([`MatrixEvent::DraftSaved`], [`MatrixEvent::DraftNotSaved`]): until then the
        /// last one of a conversation may be nowhere but in the app.
        save: u64,
    },
    /// The server has ended the session of `user_id` ([`MatrixEvent::NeedLogin`],
    /// [`MatrixEvent::NeedReauth`]): the last the app has of the drafts it knows, for the
    /// store of that session, which may lack what was typed or sent just before. From there
    /// they come back after a login on a new device ([`MatrixEvent::DraftsCameBack`]). With it
    /// goes how much else the app had that does not come back, for the next login to tell
    /// ([`MatrixEvent::Waited`]). Answered with [`MatrixEvent::DraftsKept`], before the next login.
    KeepDrafts {
        user_id: String,
        drafts: Vec<LastDraft>,
        unsent: Unsent,
    },
    /// The room is gone from the room list: remove its stored draft and those of
    /// these threads (by the event they start at), unless the account is still in
    /// the room after all.
    ForgetDrafts {
        room_id: String,
        threads: Vec<String>,
    },
    /// Adds a user to `m.ignored_user_list`.
    IgnoreUser {
        request: u64,
        user_id: String,
    },
    /// Removes a user from `m.ignored_user_list`.
    UnignoreUser {
        request: u64,
        user_id: String,
    },
    /// Reports an offending message to the homeserver.
    ReportContent {
        room_id: String,
        event_id: String,
        reason: Option<String>,
    },
    /// Searches the homeserver's user directory by name or MXID.
    SearchUsers {
        generation: u64,
        query: String,
    },
    /// Cancels any running user directory search.
    CancelUserSearch,
    /// The account's sessions, the key backup, and message keys to and from a file.
    Devices(DevicesCmd),
    /// The account's notification keywords: list, add, remove.
    Keywords(KeywordsCmd),
    /// Push while the browser app is closed: what the server offers, this device's
    /// pusher.
    Push(PushCmd),
    /// People whose encryption identity changed: the open room's list, and the
    /// answers to it.
    Identity(IdentityCmd),
    /// Saved messages: who wrote them and what they say, for their list.
    Saved(SavedCmd),
    /// Try once more to read a message that could not be decrypted: look for its key
    /// in the key backup and decrypt again. Answered with
    /// [`MatrixEvent::DecryptionRetried`].
    RetryDecryption {
        room_id: String,
        event_id: String,
    },
    /// The JSON of a message as the timeline holds it, for the message details popup.
    /// Answered with [`MatrixEvent::Source`].
    FetchSource {
        request: u64,
        room_id: String,
        item: ItemRef,
    },
    /// Edit history (`m.replace` relations) of an edited message, for Message details.
    /// Answered with [`MatrixEvent::EditHistory`].
    FetchEditHistory {
        request: u64,
        room_id: String,
        item: ItemRef,
    },
    /// Fetches profile, verification state, and shared rooms for User Info.
    FetchUserProfile {
        request: u64,
        user_id: String,
        room_id: Option<String>,
    },
    /// Changes the account's global display name.
    SetOwnDisplayName {
        name: Option<String>,
    },
    /// Uploads and sets a new account avatar picture, from disk or from memory.
    SetOwnAvatar {
        source: crate::files::Source,
        /// Whether it goes without its metadata, as the setting is.
        metadata: Metadata,
    },
    /// Clears the account's avatar picture.
    RemoveOwnAvatar,
    /// Searches the public room directory on this or another server.
    SearchDirectory {
        generation: u64,
        query: String,
        server: Option<String>,
    },
    /// Loads the next page for the active room directory search.
    DirectoryNextPage {
        generation: u64,
    },
    /// Aborts any in-flight public room directory search.
    CancelDirectorySearch,
    /// Asks for a page of the room's threads, newest activity first (the homeserver's
    /// thread list). Answered with [`MatrixEvent::Threads`] or
    /// [`MatrixEvent::ThreadsFailed`] for `generation`; a newer request replaces one
    /// that is still running.
    ListThreads {
        room_id: String,
        /// Where the previous page ended; `None` for the first page.
        from: Option<String>,
        /// Only threads the user started or answered in.
        mine: bool,
        generation: u64,
    },
    /// What `matrix-rat serve` asks for: send a text, read a room, watch a room.
    /// Never sent by the app.
    #[cfg(not(target_family = "wasm"))]
    Agent(AgentCmd),
    /// A stretch of a room's messages as text: an archive of the room written to a
    /// file, or what is unread for a summary.
    Collect(CollectCmd),
    /// The doctor was opened: measure the stores and the cached media. Answered with
    /// [`MatrixEvent::DoctorStoreSizes`] and [`MatrixEvent::DoctorMediaMetrics`] for
    /// `generation`; a newer request replaces one that is still running.
    MeasureStores {
        generation: u64,
    },
    /// Decline an incoming `m.rtc.notification` call event.
    DeclineCall {
        room_id: String,
        event_id: String,
    },
    /// Build a verified `https://matrix.to/#/...` permalink from the room's own ID/alias.
    OpenCallLink {
        room_id: String,
    },
    /// Look up the first event in `room_id` at or after `ts_ms` (Matrix 1.6).
    /// Answered with [`MatrixEvent::DateEvent`].
    EventByTimestamp {
        request: u64,
        room_id: String,
        ts_ms: u64,
    },
}

/// Never prints the password or the recovery key, nor a message, a path or an id of a
/// room, an event or a user, so commands are safe to log.
impl std::fmt::Debug for MatrixCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl MatrixCmd {
    /// Like `Debug`, with the ids of rooms, events and users (and the address and name
    /// a login is for), for tests to tell commands apart.
    #[cfg(test)]
    pub fn describe(&self) -> String {
        self.shown(true)
    }

    /// `ids`: with ids, which only tests may ask for.
    pub(in crate::matrix) fn shown(&self, ids: bool) -> String {
        let (name, parts) = self.name_and_parts(ids);
        crate::logsafe::shape(name, parts)
    }

    pub(in crate::matrix) fn name_and_parts(
        &self,
        ids: bool,
    ) -> (&'static str, Vec<Option<String>>) {
        let id = |id: &str| ids.then(|| id.to_owned());
        match self {
            Self::LoginPassword {
                homeserver,
                username,
                ..
            } => (
                "LoginPassword",
                vec![ids.then(|| format!("{username} at {homeserver}"))],
            ),
            Self::LoginBrowser { homeserver } => ("LoginBrowser", vec![id(homeserver)]),
            Self::LoginQr {
                request,
                homeserver,
            } => ("LoginQr", vec![Some(request.to_string()), id(homeserver)]),
            Self::LoginQrDigits { request, .. } => {
                ("LoginQrDigits", vec![Some(request.to_string())])
            }
            Self::CancelLogin => ("CancelLogin", vec![]),
            Self::RetryRestore => ("RetryRestore", vec![]),
            Self::Recover { .. } => ("Recover", vec![]),
            Self::OpenRoom { room_id, .. } => ("OpenRoom", vec![id(room_id)]),
            Self::CloseRoom => ("CloseRoom", vec![]),
            Self::OpenEvent {
                room_id,
                generation,
                ..
            } => (
                "OpenEvent",
                vec![id(room_id), Some(format!("generation {generation}"))],
            ),
            Self::CancelOpenEvent { generation } => (
                "CancelOpenEvent",
                vec![Some(format!("generation {generation}"))],
            ),
            Self::Paginate { room_id, .. } => ("Paginate", vec![id(room_id)]),
            Self::PaginateForwards { room_id, .. } => ("PaginateForwards", vec![id(room_id)]),
            // Message text is private too.
            Self::Send { room_id, .. } => ("Send", vec![id(room_id)]),
            Self::Edit { room_id, .. } => ("Edit", vec![id(room_id)]),
            Self::WatchEdits(edits) => ("WatchEdits", vec![Some(edits.len().to_string())]),
            Self::SendPoll { room_id, .. } => ("SendPoll", vec![id(room_id)]),
            Self::EditPoll { room_id, .. } => ("EditPoll", vec![id(room_id)]),
            Self::VotePoll { room_id, .. } => ("VotePoll", vec![id(room_id)]),
            Self::EndPoll { room_id, .. } => ("EndPoll", vec![id(room_id)]),
            Self::EnsureEmotePacks { room_id } => (
                "EnsureEmotePacks",
                vec![Some(format!("has_room: {}", room_id.is_some()))],
            ),
            Self::SetImagePackEnabledGlobally {
                room_id, enabled, ..
            } => (
                "SetImagePackEnabledGlobally",
                vec![id(room_id), Some(enabled.to_string())],
            ),
            Self::SendSticker { dimensions, .. } => (
                "SendSticker",
                vec![Some(format!("has_dims: {}", dimensions.is_some()))],
            ),
            Self::ToggleReaction { room_id, .. } => ("ToggleReaction", vec![id(room_id)]),
            Self::Redact { room_id, .. } => ("Redact", vec![id(room_id)]),
            Self::Pin {
                room_id, pinned, ..
            } => ("Pin", vec![id(room_id), Some(pinned.to_string())]),
            Self::FetchPinned { room_id } => ("FetchPinned", vec![id(room_id)]),
            Self::Forward {
                from_room_id,
                to_room_id,
                ..
            } => (
                "Forward",
                vec![ids.then(|| format!("{from_room_id} -> {to_room_id}"))],
            ),
            Self::Retry { room_id, .. } => ("Retry", vec![id(room_id)]),
            Self::Discard { room_id, .. } => ("Discard", vec![id(room_id)]),
            Self::Typing { room_id, typing } => {
                ("Typing", vec![id(room_id), Some(typing.to_string())])
            }
            Self::MarkRead { room_id, .. } => ("MarkRead", vec![id(room_id)]),
            Self::SetUnread { room_id, unread } => {
                ("SetUnread", vec![id(room_id), Some(unread.to_string())])
            }
            Self::MarkRoomsRead { room_ids, .. } => (
                "MarkRoomsRead",
                vec![Some(format!("{} rooms", room_ids.len()))],
            ),
            Self::Join { room_id } => ("Join", vec![id(room_id)]),
            Self::Logout => ("Logout", vec![]),
            Self::Previews(wanted) => ("Previews", vec![Some(wanted.to_string())]),
            Self::NudgeSync => ("NudgeSync", vec![]),
            Self::NudgeSyncAfterFocus => ("NudgeSyncAfterFocus", vec![]),
            Self::NetworkGone => ("NetworkGone", vec![]),
            Self::PauseSync => ("PauseSync", vec![]),
            Self::ResumeSync => ("ResumeSync", vec![]),
            Self::Abandon => ("Abandon", vec![]),
            Self::Shutdown => ("Shutdown", vec![]),
            // The source of an encrypted file carries its key.
            Self::FetchImage { full, .. } => ("FetchImage", vec![Some(format!("full: {full}"))]),
            Self::FetchAvatar { .. } => ("FetchAvatar", vec![]),
            Self::FetchEmotePicture { .. } => ("FetchEmotePicture", vec![]),
            Self::FetchAnimation { viewer, .. } => {
                ("FetchAnimation", vec![Some(format!("viewer: {viewer}"))])
            }
            Self::FetchBrowserAnim { max_bytes, .. } => (
                "FetchBrowserAnim",
                vec![Some(format!("max_bytes: {max_bytes}"))],
            ),
            // The address is from a message.
            Self::LinkPreview { .. } => ("LinkPreview", vec![]),
            Self::Verification(command) => ("Verification", vec![Some(format!("{command:?}"))]),
            Self::SaveFile { to, open, .. } => (
                "SaveFile",
                vec![Some(format!("{to:?}")), Some(format!("open: {open}"))],
            ),
            // The source of an encrypted file carries its key; the folder is a path.
            Self::FetchAudio { id, .. } => ("FetchAudio", vec![Some(format!("sound {id}"))]),
            Self::CancelAudio => ("CancelAudio", vec![]),
            Self::FetchVideo { id, max_bytes, .. } => (
                "FetchVideo",
                vec![
                    Some(format!("video {id}")),
                    Some(format!("max {max_bytes}")),
                ],
            ),
            Self::CancelVideo => ("CancelVideo", vec![]),
            Self::FetchSpeech { id, .. } => ("FetchSpeech", vec![Some(format!("run {id}"))]),
            Self::CancelSpeech { id } => ("CancelSpeech", vec![Some(format!("run {id}"))]),
            Self::OpenThread { room_id, root, .. } => ("OpenThread", vec![id(room_id), id(root)]),
            Self::InThread { root, command } => {
                ("InThread", vec![id(root), Some(command.shown(ids))])
            }
            // Paths can say a lot about the user; the caption is message text.
            Self::SendFiles { room_id, files, .. } => {
                let voices = files.iter().filter(|file| file.voice.is_some()).count();
                (
                    "SendFiles",
                    vec![
                        id(room_id),
                        Some(format!("{} files", files.len())),
                        (voices > 0).then(|| format!("{voices} voice")),
                    ],
                )
            }
            Self::TakeFileOut { at, .. } => ("TakeFileOut", vec![Some(format!("file {at}"))]),
            // The room only with ids; the file's name and the caption never.
            Self::BigUpload(command) => (
                "BigUpload",
                vec![
                    match command {
                        BigUploadCmd::Start { room_id, .. }
                        | BigUploadCmd::Waiting { room_id, .. } => id(room_id),
                        BigUploadCmd::Cancel { .. }
                        | BigUploadCmd::Forget { .. }
                        | BigUploadCmd::Told
                        | BigUploadCmd::Keep { .. } => None,
                    },
                    Some(format!("{command:?}")),
                ],
            ),
            Self::WaitedTold => ("WaitedTold", vec![]),
            Self::AskQueued { .. } => ("AskQueued", vec![]),
            Self::FetchMembers { room_id } => ("FetchMembers", vec![id(room_id)]),
            Self::Manage(command) => ("Manage", vec![Some(command.shown(ids))]),
            Self::ReauthPassword { .. } => ("ReauthPassword", vec![]),
            Self::ReauthBrowser => ("ReauthBrowser", vec![]),
            // Query text is private too.
            Self::SearchMessages { generation, .. } => (
                "SearchMessages",
                vec![Some(format!("generation {generation}"))],
            ),
            Self::CancelSearch => ("CancelSearch", vec![]),
            Self::SearchHistory { enabled } => {
                ("SearchHistory", vec![Some(format!("enabled: {enabled}"))])
            }
            // A draft is message text.
            Self::SaveDraft { room_id, text, .. } => (
                "SaveDraft",
                vec![id(room_id), Some(format!("{} bytes", text.len()))],
            ),
            Self::KeepDrafts { drafts, .. } => {
                ("KeepDrafts", vec![Some(format!("{} drafts", drafts.len()))])
            }
            Self::ForgetDrafts { room_id, threads } => (
                "ForgetDrafts",
                vec![id(room_id), Some(format!("{} threads", threads.len()))],
            ),
            Self::IgnoreUser { .. } => ("IgnoreUser", vec![]),
            Self::UnignoreUser { .. } => ("UnignoreUser", vec![]),
            Self::ReportContent { room_id, .. } => ("ReportContent", vec![id(room_id)]),
            Self::SearchUsers { generation, .. } => (
                "SearchUsers",
                vec![Some(format!("generation {generation}"))],
            ),
            Self::CancelUserSearch => ("CancelUserSearch", vec![]),
            Self::Devices(command) => ("Devices", vec![Some(format!("{command:?}"))]),
            // The inner command prints no keyword.
            Self::Keywords(command) => ("Keywords", vec![Some(format!("{command:?}"))]),
            // Nor this one a key or an address.
            Self::Push(command) => ("Push", vec![Some(format!("{command:?}"))]),
            // Nor this one a room or a person.
            Self::Identity(command) => ("Identity", vec![Some(format!("{command:?}"))]),
            // The inner command prints no room and no message.
            Self::Saved(command) => ("Saved", vec![Some(format!("{command:?}"))]),
            Self::RetryDecryption { room_id, .. } => ("RetryDecryption", vec![id(room_id)]),
            // Which message is private too.
            Self::FetchSource { request, .. } => {
                ("FetchSource", vec![Some(format!("request {request}"))])
            }
            Self::FetchEditHistory { request, .. } => {
                ("FetchEditHistory", vec![Some(format!("request {request}"))])
            }
            Self::FetchUserProfile {
                request, room_id, ..
            } => (
                "FetchUserProfile",
                vec![
                    Some(format!("request {request}")),
                    Some(format!("has_room: {}", room_id.is_some())),
                ],
            ),
            Self::SetOwnDisplayName { name } => (
                "SetOwnDisplayName",
                vec![Some(format!("clear: {}", name.is_none()))],
            ),
            // A path or bytes: which, and how many bytes.
            Self::SetOwnAvatar { source, .. } => {
                ("SetOwnAvatar", vec![Some(format!("{source:?}"))])
            }
            Self::RemoveOwnAvatar => ("RemoveOwnAvatar", vec![]),
            Self::SearchDirectory {
                generation, server, ..
            } => (
                "SearchDirectory",
                vec![
                    Some(format!("generation {generation}")),
                    Some(format!(
                        "federated: {}",
                        server.as_deref().is_some_and(|s| !s.trim().is_empty())
                    )),
                ],
            ),
            Self::DirectoryNextPage { generation } => (
                "DirectoryNextPage",
                vec![Some(format!("generation {generation}"))],
            ),
            Self::CancelDirectorySearch => ("CancelDirectorySearch", vec![]),
            // Which room is not said; the token is the server's.
            Self::ListThreads {
                from,
                mine,
                generation,
                ..
            } => (
                "ListThreads",
                vec![
                    Some(format!("generation {generation}")),
                    Some(format!("more: {}", from.is_some())),
                    Some(format!("mine: {mine}")),
                ],
            ),
            // The inner command prints no room and no text.
            #[cfg(not(target_family = "wasm"))]
            Self::Agent(command) => ("Agent", vec![Some(command.shown(ids))]),
            Self::Collect(command) => ("Collect", vec![Some(command.shown(ids))]),
            Self::MeasureStores { generation } => (
                "MeasureStores",
                vec![Some(format!("generation {generation}"))],
            ),
            Self::DeclineCall { room_id, .. } => ("DeclineCall", vec![id(room_id)]),
            Self::OpenCallLink { room_id } => ("OpenCallLink", vec![id(room_id)]),
            Self::EventByTimestamp {
                request, room_id, ..
            } => (
                "EventByTimestamp",
                vec![Some(format!("request {request}")), id(room_id)],
            ),
        }
    }
}
