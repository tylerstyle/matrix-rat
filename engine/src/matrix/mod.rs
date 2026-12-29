//! The Matrix side of the app. Everything that talks to the SDK lives in this module and
//! runs on its own task; the UI only sees [`MatrixCmd`] and [`MatrixEvent`].

mod access;
#[cfg(not(target_family = "wasm"))]
mod agent;
mod asked;
mod auth;
mod big_upload;
mod bridge;
mod cache;
mod calls;
mod channel;
// The fault proxy of the server-backed tests of network trouble.
#[cfg(all(test, not(target_family = "wasm")))]
mod chaos;
mod collect;
pub use channel::{MatrixEventRx, MatrixEventTx, matrix_event_channel};
mod convert;
mod creators;
pub(crate) mod crypto_handle;
mod dehydrated;
#[cfg(all(test, not(target_family = "wasm")))]
mod dehydrated_sdk;
mod devices;
mod direct;
mod directory;
mod drafts;
mod emotes;
mod ended;
mod fence;
mod first_room;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) mod fuzzing;
mod grant;
mod home;
mod identity;
mod invite;
mod invited;
#[cfg(not(target_family = "wasm"))]
mod keyring;
mod keywords;
mod lanes;
mod late_devices;
mod late_members;
mod latest;
mod left;
mod levels;
mod manage;
#[cfg(all(test, not(target_family = "wasm")))]
mod many_rooms;
mod media;
pub(crate) use media::BUSY_DOWNLOAD;
pub(crate) use media::Checked;
// The browser's media store; built natively for its tests.
#[cfg(any(target_family = "wasm", test))]
mod media_store;
mod moderation;
mod names;
mod notify;
mod on_server;
mod outbox;
mod own_keys;
mod own_lists;
mod paging;
mod people;
mod previews;
mod push;
mod qr_login;
mod receipts;
mod recovery;
mod refused_token;
#[cfg(all(test, not(target_family = "wasm")))]
mod relogin;
mod requests;
mod rooms;
mod safety;
mod saved;
mod saving;
mod sdk_error;
pub(crate) mod search;
mod search_history;
#[cfg(not(target_family = "wasm"))]
mod session;
#[cfg(target_family = "wasm")]
use auth::browser as session;
#[cfg(test)]
pub(crate) use rooms::measure::sample_messages;
#[cfg(test)]
pub(crate) use session::sqlite_store_config;
mod source;
mod spaces;
mod still_joined;
mod stores;
mod sync_retry;
mod threads;
mod unwedge;
mod upload;
mod verify;
pub(crate) mod waited;
use stores::measure_stores;

#[cfg(test)]
pub use access::AllowedSpace;
#[cfg(any(test, feature = "fuzzing"))]
pub use access::KnownRules;
pub use access::{AllowLock, RoomAllow, RoomGuestAccess};
#[cfg(not(target_family = "wasm"))]
pub use agent::{
    AgentCmd, AgentEvent, FileToSend, Found, HeldFile, MAX_WATCHED as AGENT_MAX_WATCHED,
};
// For the tests of the agent channel: how much of a batch a watch is told.
#[cfg(all(test, not(target_family = "wasm")))]
pub use agent::WATCH_TAIL as AGENT_WATCH_TAIL;
pub use auth::{Hold, SecretStoreMode};
// For the login screen, which says what a server on plain http means.
pub(crate) use auth::https_or_loopback;
// For the app's tests: the longest note the login screen gets after a logout.
#[cfg(test)]
pub(crate) use auth::LOGGED_OUT_EXPIRED;
// For the browser's shell: the answer of a login by the browser, whether one is
// offered on this page, and the browser session write/panic fences.
#[cfg(target_family = "wasm")]
pub use auth::browser::{
    abandon_browser_on_panic, browser_login_offered, hand_over_oauth_answer,
    is_browser_write_fenced, is_oauth_answer, set_browser_write_fenced,
};
pub use calls::{RingingCall, checked_matrix_to_url};
pub use collect::{
    ARCHIVE_EVENTS, Archived, CollectCmd, CollectEvent, GalleryEnd, LAST_EVENTS, UnreadText,
    WalkMemory,
};
pub use dehydrated::{CatchCmd, CatchOutcome, Catching, Fetching};
pub use devices::{
    BackupUpload, DevicesCmd, DevicesEvent, ServerBackup, Session, SessionList, SessionTrust,
    SignOutOutcome,
};
pub use direct::{Attempt, DirectSend};
#[cfg(any(test, feature = "fuzzing"))]
pub use directory::PreviewJoinRule;
pub use directory::{DirectoryPage, PreviewMembership, PublicRoom, RoomPreview};
pub use drafts::last::LastDraft;
pub(crate) use drafts::{below_stored, holds};
#[cfg(any(test, feature = "fuzzing"))]
pub use emotes::EmotePack;
pub(crate) use emotes::clean_shortcode;
pub use emotes::{CustomEmoji, EmoteCatalog, MAX_SHORTCODE_LEN, StickerItem, is_valid_mxc};
use ended::Ended;
use fence::Unfenced;
#[cfg(any(test, feature = "fuzzing"))]
pub use grant::CodeData;
pub use grant::{GrantEnd, GrantStep, GrantSupport};
pub use identity::{IdentityCmd, IdentityEvent, OWN_REPLACED, Watch as IdentityWatch};
#[cfg(test)]
pub use invite::IdentityKey;
pub use invite::{Doubt, InviteFailed, LOOK as PAST_LOOK, PastMessages, PastShared};
pub use recovery::{Recovered, RecoveryKey, RecoveryOutcome};
// For `crate::logsafe`, which turns it into a word for the log.
#[cfg(not(target_family = "wasm"))]
pub(crate) use keyring::KeyringError;
pub use keywords::{KeywordsCmd, KeywordsEvent, MAX_KEYWORDS, shown_keywords};
pub use lanes::{Step as LaneStep, Waiting};
#[cfg(any(test, feature = "fuzzing"))]
pub use manage::RoomSettingsPower;
pub use manage::{
    Change, ManageCmd, ManageEvent, MemberRole, NotifyLevel, PermissionsEdit, RoomDetails,
    RoomHistory, RoomImagePackInfo, RoomJoinRule, RoomKnockRequest, RoomMember, RoomPermissions,
    RoomRetention,
};
pub(crate) use names::UNNAMED_ROOM;
pub use notify::{FRESH as NOTICE_FRESH, Notice};
pub use push::{PushCmd, PushEvent};
pub use qr_login::{Left, QrLoginEnd, QrLoginStep};
// For `crate::logsafe` too.
pub(crate) use big_upload::noted_name;
pub use big_upload::{BigUploadCmd, BigUploadState, BigUploadUpdate, Interrupted, WaitingFile};
pub use own_keys::OwnKeys;
pub(crate) use paging::PageError;
pub use people::{
    Membership, OwnProfile, OwnProfileAction, UserProfile, UserSharedRoom, UserVerifyStatus,
    fallback_localpart,
};
pub use saved::{MAX_FETCH as SAVED_MAX_FETCH, SavedCmd, SavedEvent};
#[cfg(target_family = "wasm")]
pub(crate) use sdk_error::CopiedError;
use sdk_error::SdkResult;
pub use search::SearchHit;
pub use search_history::HistoryRun;
// For the log's word for it (`crate::logsafe`).
#[cfg(not(target_family = "wasm"))]
pub(crate) use session::PlainHttp;
pub use session::{ReauthKind, ReauthTarget};
#[cfg(any(test, feature = "fuzzing"))]
pub use source::EditVersion;
pub use source::{
    EDIT_HISTORY_BUDGET, EditHistory, EditHistoryStop, EventSource, MAX_EDIT_PAGES,
    MAX_EDIT_VERSIONS, ReactionSenders, SOURCE_MAX, SourceKind,
};
pub use spaces::{SpaceChild, SpaceDetails, SpaceEdit, SpaceSummary};
pub use threads::ThreadPage;
pub use upload::OutgoingFile;
// For the app, which does not record yet: so far only tests make one.
pub use upload::VoiceMeta;
pub use verify::{
    Answer, BackupStatus, DeviceTrust, Identity, SET_UP_ELSEWHERE, SasEmoji, Security,
    SetUpOutcome, THIS_DEVICE_FIRST, VerifyCmd, VerifyStage, VerifyUpdate,
};
pub use waited::{Queued, Unsent, Waited};

use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::{StreamExt, pin_mut};
use matrix_sdk::encryption::recovery::RecoveryState;
use matrix_sdk::notification_settings::RoomNotificationMode;
use matrix_sdk::{Client, RoomState, SessionChange};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use matrix_sdk_ui::room_list_service::filters::new_filter_non_left;
use matrix_sdk_ui::sync_service::{State, SyncService};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use self::home::Home;
use crate::format::Outgoing;
use crate::model::{ItemRef, Message, PinnedMessage, RoomPower};
use crate::paths::Paths;
use crate::picture_metadata::Metadata;
use crate::rt;

/// Rooms shown before the user scrolls for more. Paging arrives with the timeline work.
const ROOM_PAGE: usize = 10_000;
/// Rooms (from the top of the list) that get a latest-message preview.
const LATEST_ROOMS: usize = 500;
/// How long after a change of the room list (its rooms, their counts, members, who is
/// ignored) its summary is made: once for all the changes in that time. A sync brings
/// several at once, and each summary reads every room: made per change, a phone's page
/// had them back to back. The first list after a start goes at once.
const ROOMS_SETTLE: std::time::Duration = std::time::Duration::from_millis(30);
/// Only restart a `Running` sync on `NudgeSync` if no sync response landed for this long.
const SYNC_NUDGE_STALE: Duration = Duration::from_secs(10);
/// The same for [`MatrixCmd::NudgeSyncAfterFocus`]: longer than a long poll of a quiet
/// account (30 s), so that switching windows does not stop a sync that is fine.
const SYNC_FOCUS_STALE: Duration = Duration::from_secs(40);
/// How long after a start the sync is stopped at the soonest (on the terminal), and how
/// often a stop that has not ended is told again to the room list's loop ([`stop_sync`]).
const SYNC_STOP_AGAIN: Duration = Duration::from_millis(50);
/// A sync that runs and has had no answer of the server for this long has stalled, and
/// is started again: a long poll comes back within 30 s however quiet the
/// account, the room list's and the encryption's alike. Without this the bar said
/// "Synced" while nothing came: in the browser for good (nothing ends a request there),
/// natively for about three minutes (the SDK gives a sync request 60 s and three tries),
/// or twice the `retry_after` of a 429 (20 minutes for 600 s): a stall caps that wait.
pub const SYNC_STALL: Duration = Duration::from_secs(90);
/// How long what is to be sent waits for the sync after its start or an outage, and then for the
/// room list (see `outbox`). That takes a second or two as a rule; a server that answers no
/// sync may still take a message.
const LIST_PATIENCE: Duration = Duration::from_secs(10);

/// The path of a folder for a test, with `name` in it: another one with each call. A store
/// that was let go of closes its files a moment later, and one that is opened in the same
/// folder meanwhile reads what the other is just writing (a round of a loop after another).
#[cfg(test)]
pub(crate) fn test_folder(name: &str) -> std::path::PathBuf {
    static NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let number = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("matrix-rat-{name}-{}-{number}", std::process::id());
    std::env::temp_dir().join(name)
}

fn should_restart_running_sync(since_last_response: Duration, stale: Duration) -> bool {
    since_last_response >= stale
}

/// A password, a passphrase or a recovery key on its way to the worker: wiped from
/// memory when dropped. See [`crate::lineedit::LineEdit`] for what that does not
/// cover.
pub type Secret = zeroize::Zeroizing<String>;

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
    /// [`MatrixEvent::EditQueued`], [`MatrixEvent::EditNotSent`] or [`MatrixEvent::EditUnsure`].
    Edit {
        /// The app's number for this change, among those of its messages.
        send: u64,
        room_id: String,
        item: ItemRef,
        message: Outgoing,
    },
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
    /// Pause the sync service and send queue before the browser freezes the tab (`A1-8`, `A1-9`).
    PauseSync,
    /// Resume the sync service and send queue after the browser unfreezes the tab (`A1-8`, `A1-9`).
    ResumeSync,
    /// Stop the worker immediately without writing drafts, uploads, or tokens (`H1` / `M1`:
    /// used after losing `mr.worker` on freeze takeover or fatal JS trap).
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
    /// The user takes the file at `at` out of the [`MatrixCmd::SendFiles`] `send`; answered
    /// with [`MatrixEvent::FileTakenOut`].
    TakeFileOut {
        send: u64,
        at: usize,
    },
    /// A file larger than `files::BIG_FILE` that the browser holds: sent in slices,
    /// around the send queue (`big_upload`). In a thread when it comes in an
    /// [`MatrixCmd::InThread`].
    BigUpload(BigUploadCmd),
    /// The app has told the user what waited in earlier sessions ([`Waited`]).
    WaitedTold,
    /// Whether something waits to be sent, before a logout; answered with
    /// [`MatrixEvent::Queued`].
    AskQueued {
        request: u64,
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
        /// Say [`MatrixEvent::DraftSaved`] once it is stored: until then `text` is kept
        /// elsewhere too.
        tell: bool,
    },
    /// The server has ended the session of `user_id` ([`MatrixEvent::NeedLogin`],
    /// [`MatrixEvent::NeedReauth`]): the last the app has of the drafts it knows, for the
    /// store of that session, which may lack what was typed or sent just before. From there
    /// they come back after a login on a new device ([`MatrixEvent::DraftsCameBack`]). Answered
    /// with [`MatrixEvent::DraftsKept`], before the next login.
    KeepDrafts {
        user_id: String,
        drafts: Vec<LastDraft>,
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
    fn shown(&self, ids: bool) -> String {
        let (name, parts) = self.name_and_parts(ids);
        crate::logsafe::shape(name, parts)
    }

    fn name_and_parts(&self, ids: bool) -> (&'static str, Vec<Option<String>>) {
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

/// Outcome error of [`MatrixCmd::EventByTimestamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateJumpError {
    NotFound,
    Unsupported,
    Failed,
}

/// What became of a message after [`MatrixCmd::RetryDecryption`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retried {
    Decrypted,
    /// Still no key.
    StillLocked,
    /// No longer in the timeline as a message of its own: decrypted into an edit or
    /// a reaction (which show on the message they belong to), or no longer loaded.
    /// Which of the two cannot be told.
    Gone,
}

#[derive(Clone, PartialEq, Eq)]
pub enum SyncStatus {
    /// Started, and no answer of the server yet.
    Connecting,
    /// The server answers.
    Synced,
    /// It runs, and for longer than a long poll takes no answer has come
    /// ([`sync_retry::PATIENCE`]).
    NoAnswer,
    Offline,
    Error(String),
    Stopped,
}

/// Hand-written: an error is the SDK's own text.
impl std::fmt::Debug for SyncStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Connecting => "Connecting",
            Self::Synced => "Synced",
            Self::NoAnswer => "NoAnswer",
            Self::Offline => "Offline",
            Self::Error(_) => "Error",
            Self::Stopped => "Stopped",
        })
    }
}

/// The sync's last failure, for Settings > Connection and the browser's offer to load
/// the page anew. Nothing in it is private (see [`crate::logsafe::Why`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTrouble {
    /// What failed, in a few words: "store: TransactionInactiveError", "HTTP 502",
    /// "network: request failed".
    pub why: String,
    /// When, on the clock ("07:20").
    pub at: String,
    /// Failures in a row, this one included.
    pub in_a_row: u32,
    /// The app failed with what the server sent, several times in a row, and the sync
    /// has not held since: in the browser, loading the page anew is worth offering (it
    /// ended such a loop on an iPhone).
    pub reload: bool,
}

/// Whether this device can read encrypted history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStatus {
    Unknown,
    /// Nothing to do: recovery is set up and this device has the keys.
    Ready,
    /// The account has no recovery set up.
    NotSetUp,
    /// The account has recovery, but this device still needs the recovery key.
    NeedsKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomCategory {
    Invite,
    Knock,
    Favourite,
    Person,
    Room,
    LowPriority,
}

impl RoomCategory {
    #[cfg(test)]
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Invite | Self::Knock)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct RoomSummary {
    pub id: String,
    pub name: String,
    pub category: RoomCategory,
    /// Notification count, shown as a badge.
    pub notifications: u64,
    /// The latest message in one line ("ann: see you then"), if known.
    pub preview: Option<String>,
    /// The count as the server reports it; unlike ours it needs nothing from us.
    pub server_notifications: u64,
    pub mention: bool,
    /// Unread mention count for this room.
    pub mentions: u64,
    /// Has unread messages, even if they do not notify.
    pub unread: bool,
    /// The user marked the room as unread by hand, here or in another client.
    pub marked_unread: bool,
    /// `mxc://` address of the room's picture (for a chat with one person without
    /// a picture of its own: that person's).
    pub avatar: Option<String>,
    /// Canonical alias (e.g. `#rust:matrix.org`), when set.
    pub alias: Option<String>,
    /// True for direct chats (`m.direct`), even when moved to Favourites or Low priority.
    pub direct: bool,
    /// True when the room's notification mode is `Mute`.
    pub muted: bool,
    /// Encrypted, or not known to be unencrypted yet.
    pub encrypted: bool,
    /// Number of unique participants currently in an active room call (`m.call.member`).
    pub call_participants: usize,
    /// The room it continues in (it was upgraded or closed), and the room it continues.
    pub lineage: crate::replaced::Lineage,
}

/// Hand-written: which room, its name and its latest message stay out of logs.
impl std::fmt::Debug for RoomSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomSummary")
            .field("category", &self.category)
            .field("notifications", &self.notifications)
            .field("mention", &self.mention)
            .field("mentions", &self.mentions)
            .field("unread", &self.unread)
            .field("marked_unread", &self.marked_unread)
            .field("direct", &self.direct)
            .field("muted", &self.muted)
            .field("encrypted", &self.encrypted)
            .field("call_participants", &self.call_participants)
            .field("lineage", &self.lineage)
            .finish_non_exhaustive()
    }
}

impl RoomSummary {
    #[cfg(test)]
    pub fn is_pending(&self) -> bool {
        self.category.is_pending()
    }
}

/// A user returned by the homeserver's user directory search.
#[derive(Clone, PartialEq, Eq)]
pub struct UserMatch {
    pub user_id: String,
    pub display_name: Option<String>,
    /// Safe `mxc://` address of the user's avatar, if any.
    pub avatar: Option<String>,
}

impl std::fmt::Debug for UserMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserMatch")
            .field("has_name", &self.display_name.is_some())
            .field("has_avatar", &self.avatar.is_some())
            .finish()
    }
}

/// Metadata attached to [`MatrixEvent::Timeline`] when it shows a detached
/// slice centered around an older event rather than the live tip.
#[derive(Clone, PartialEq, Eq)]
pub struct DetachedTimeline {
    /// Event id the detached slice was centered on.
    pub target_event: String,
    /// Thread root event id when `/context` resolved to a thread timeline.
    pub thread_root: Option<String>,
    /// Whether forward pagination has already reached the live end.
    pub reached_end: bool,
}

/// Hand-written: which event and thread stay out of logs.
impl std::fmt::Debug for DetachedTimeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetachedTimeline")
            .field("thread", &self.thread_root.is_some())
            .field("reached_end", &self.reached_end)
            .finish_non_exhaustive()
    }
}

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
    /// (the worker tries again every [`TOKENS_RETRY`] until one works), `true` once one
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
    /// Before `LoggedIn`: the store has got drafts for these rooms and threads, of texts that
    /// waited when an earlier session ended ([`Waited`]). Whatever is kept for them, here or in
    /// the drafts file, was written before anybody knew of that: it goes below, and takes the
    /// place of nothing there.
    DraftsCameBack {
        /// None: there may be some anywhere, the store could not tell.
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
    /// Outcome of [`VerifyCmd::SetUp`].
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
    /// they were given: it is in the send queue, or it cannot be sent, and the reason names
    /// it. The others go on, and the answer to the whole comes after this. The first that
    /// cannot be sent is told by [`MatrixEvent::FilesNotSent`] instead.
    FileOfSend {
        send: u64,
        at: usize,
        result: Result<(), String>,
    },
    /// The answer to [`MatrixCmd::TakeFileOut`]. `taken`: the file does not go; nothing is said of
    /// it any more, and nothing of its send if none is left. Otherwise it is being read, or
    /// went.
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
    /// It was not sent, and why: what was written goes back, as a change of that message.
    EditNotSent {
        send: u64,
        reason: String,
    },
    /// The session ended while it was being put into the send queue: it may go out all the same.
    EditUnsure(u64),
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
    /// How a [`MatrixCmd::BigUpload`] goes.
    BigUpload(BigUploadUpdate),
    /// At the start of a session: big uploads that were under way when the last page of
    /// this login stopped (closed, killed, or its session ended), and so were never
    /// sent, and how many more were (past those noted). Told once.
    BigUploadsInterrupted {
        uploads: Vec<Interrupted>,
        more: usize,
    },
    /// What waited to be sent when an earlier session ended for good ([`waited`]).
    Waited(Waited),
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
    /// A [`MatrixCmd::SaveDraft`] for the room, or for the thread starting at `thread`,
    /// could not be stored: the UI keeps the text and tries again.
    DraftNotSaved {
        room_id: String,
        thread: Option<String>,
    },
    /// A [`MatrixCmd::SaveDraft`] that asked for it (`tell`) is stored, on the disk.
    DraftSaved {
        room_id: String,
        thread: Option<String>,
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
    /// could not give it.
    ThreadsFailed {
        room_id: String,
        generation: u64,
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
    /// right after this. On unwind [`SyncStopGuard`] triggers an asynchronous
    /// `SyncService::stop()`; callers must fence any respawn against [`ActiveClientSlot`]
    /// so a second `Client` is never opened while the previous `Client` and its SQLite
    /// stores are still shutting down.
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
    /// accept room mutations until the next [`Self::LoggedIn`] arrives (`A4-4`).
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
    fn shown(&self, full: bool) -> String {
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
            Self::EditNotSent { send, reason } => (
                "EditNotSent",
                vec![Some(format!("send {send}")), text(reason)],
            ),
            Self::EditUnsure(send) => ("EditUnsure", vec![Some(format!("send {send}"))]),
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
            Self::DraftNotSaved { room_id, thread } => (
                "DraftNotSaved",
                vec![
                    id(room_id),
                    match thread {
                        Some(root) => id(root).or_else(|| Some("in a thread".to_owned())),
                        None => None,
                    },
                ],
            ),
            Self::DraftSaved { room_id, thread } => (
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

#[cfg(not(target_family = "wasm"))]
type ClientLivenessFn = Box<dyn Fn() -> bool + Send + Sync>;

/// Tracks the live worker's `Client` weakly so a crash-respawn or daemon shutdown never
/// opens a second `Client` on the same SQLite/crypto stores (`SingleProcess`) while the
/// previous `SyncService` is still tearing down.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Default)]
pub struct ActiveClientSlot(
    std::sync::Arc<std::sync::Mutex<Option<ClientLivenessFn>>>,
    #[cfg(test)] Option<HeldClient>,
);

/// Where a test holds a client, as one of the SDK's own tasks may ([`ActiveClientSlot::holding`]).
#[cfg(test)]
type HeldClient = std::sync::Arc<std::sync::Mutex<Option<Client>>>;

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for ActiveClientSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveClientSlot")
            .field("alive", &self.is_alive())
            .finish()
    }
}

#[cfg(not(target_family = "wasm"))]
impl ActiveClientSlot {
    pub(crate) fn set(&self, client: &Client) {
        let weak = client.downgrade();
        *crate::locks::lock_or_recover(&self.0) = Some(Box::new(move || weak.get().is_some()));
        #[cfg(test)]
        if let Some(held) = &self.1 {
            *crate::locks::lock_or_recover(held) = Some(client.clone());
        }
    }

    /// One that also holds the client it tracks last, and where.
    #[cfg(test)]
    pub(crate) fn holding() -> (Self, HeldClient) {
        let held = HeldClient::default();
        (Self(std::sync::Arc::default(), Some(held.clone())), held)
    }

    #[cfg(test)]
    pub(crate) fn set_for_test(&self, client: &Client) {
        self.set(client);
    }

    /// Returns `true` while the tracked `Client` (and its SQLite/crypto store handles)
    /// still has at least one strong reference alive.
    pub fn is_alive(&self) -> bool {
        let mut slot = crate::locks::lock_or_recover(&self.0);
        let alive = slot.as_ref().is_some_and(|probe| probe());
        if !alive {
            *slot = None;
        }
        alive
    }

    /// Waits up to `timeout` for the previous `Client` to drop, polling briefly.
    /// Returns `true` once no strong `Client` remains, `false` if still alive.
    pub async fn wait_until_dropped(&self, timeout: Duration) -> bool {
        let deadline = crate::time::Instant::now() + timeout;
        loop {
            if !self.is_alive() {
                return true;
            }
            let now = crate::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let step = Duration::from_millis(25).min(deadline.saturating_duration_since(now));
            rt::sleep(step).await;
        }
    }
}

#[derive(Debug, Clone)]
pub struct MatrixHandle {
    commands: UnboundedSender<MatrixCmd>,
    /// Shared write fence (`H1` / `M1`): armed synchronously before releasing `mr.worker`
    /// on freeze, takeover after freeze, or fatal JS trap so `token_saver`, `SaveDraft`,
    /// `UnknownToken`, and shutdown cannot write to shared stores or `mr.session`.
    fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fence_notify: std::sync::Arc<tokio::sync::Notify>,
    /// Whether the fence is up, for everyone who waits for it with an [`Unfenced`].
    fence_is_up: tokio::sync::watch::Sender<bool>,
    #[cfg(not(target_family = "wasm"))]
    client_slot: ActiveClientSlot,
}

impl MatrixHandle {
    /// A handle whose commands can be inspected, for tests and the fuzzers.
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn for_test() -> (Self, UnboundedReceiver<MatrixCmd>) {
        let (commands, receiver) = unbounded_channel();
        (
            Self {
                commands,
                fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
                fence_is_up: tokio::sync::watch::Sender::new(false),
                #[cfg(not(target_family = "wasm"))]
                client_slot: ActiveClientSlot::default(),
            },
            receiver,
        )
    }

    /// Weak reference slot for the worker's active `Client`, used to fence crash respawns
    /// and daemon restarts until the old `Client` and its SQLite stores have actually
    /// dropped.
    #[cfg(not(target_family = "wasm"))]
    pub fn client_slot(&self) -> ActiveClientSlot {
        self.client_slot.clone()
    }

    pub(crate) fn send(&self, command: MatrixCmd) {
        // A closed channel means the worker is gone: at shutdown, or after a crash whose
        // `WorkerCrashed` is still held back until the stores' files have closed. A save
        // sent then is lost here; the app stashes recent saves when the crash is told,
        // and the quit asks `is_gone` before it writes the drafts.
        let _ = self.commands.send(command);
    }

    /// Whether the worker is gone: its command channel is closed. A crash closes it at
    /// once, while its `WorkerCrashed` may wait seconds for the stores' files to close.
    pub fn is_gone(&self) -> bool {
        self.commands.is_closed()
    }

    /// Arms the session write fence synchronously (`H1` / `M1`): stops token saves, draft
    /// writes, sync retries, and `UnknownToken` session mutations immediately.
    pub fn arm_write_fence(&self) {
        // Before the word goes out, as in `disarm_write_fence`: whoever hears it finds it so.
        #[cfg(target_family = "wasm")]
        session::set_browser_write_fenced(true);
        fence::put_up(&self.fenced, &self.fence_is_up);
        self.fence_notify.notify_waiters();
    }

    /// Disarms the session write fence after this tab cleanly re-acquires `mr.worker`: the
    /// session is this page's again. Tokens refreshed meanwhile are saved now, by a task of
    /// their own, and wait for nothing the worker has under way: a page that was refused a
    /// write loads again soon after, and the old refresh token no longer works.
    pub fn disarm_write_fence(&self) {
        self.fenced
            .store(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(target_family = "wasm")]
        session::set_browser_write_fenced(false);
        // Told only if it was up: whoever has something under way gives it up as the fence moves.
        self.fence_is_up.send_if_modified(std::mem::take);
    }

    /// Whether this handle's write fence is currently armed.
    pub fn is_write_fenced(&self) -> bool {
        self.fenced.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Tells the worker to end immediately without flushing drafts, uploads, or tokens
    /// (`H1` / `M1`): arms the write fence synchronously and sends [`MatrixCmd::Abandon`].
    pub fn abandon(&self) {
        self.arm_write_fence();
        self.send(MatrixCmd::Abandon);
    }

    /// Tells the worker to end (as `App::shut_down_worker`), for a shell that holds a
    /// handle of its own. Again after it ended: nothing.
    pub fn shut_down(&self) {
        self.send(MatrixCmd::Shutdown);
    }

    /// Waits until the worker has ended: it takes no more commands, and has let go
    /// of the store. For a program that ends when the worker does.
    pub async fn stopped(&self) {
        self.commands.closed().await;
    }
}

/// What a worker is for, and what that turns on: the app's or `serve`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerOptions {
    /// Where the store's passphrase is kept.
    pub secret_store: SecretStoreMode,
    /// The client gets the SDK's back-pagination queue. Fixed when the client is built:
    /// with it come the latest-event and read-receipt backfills, and without it the
    /// search history cannot be fetched.
    pub back_pagination: bool,
    /// Fetch three months of history for search (the `search_history` setting). Only
    /// with `back_pagination`; changed at any time by [`MatrixCmd::SearchHistory`].
    pub search_history: bool,
    /// After login, find out whether to offer setting up recovery
    /// ([`DevicesEvent::RecoveryHint`]): a request to the server, and a wait of up to two
    /// minutes. Only where someone can see the offer.
    pub recovery_hint: bool,
    /// Look after the device that catches messages while the account is logged out
    /// (`dehydrated`). Only the app: a daemon has no use for it, nor a way to ask.
    pub catch_messages: bool,
    /// Bring back what waited to be sent when an earlier session ended ([`waited`]). Only the
    /// app: a daemon has nobody to look at a draft, and leaves it to the app.
    pub take_waited: bool,
    /// How long a running sync may go without an answer before it counts as stalled
    /// ([`SYNC_STALL`]; shorter in tests).
    pub sync_stall: Duration,
    /// How long it may before the bar says that no answer comes
    /// ([`sync_retry::PATIENCE`]; shorter in tests).
    pub sync_patience: Duration,
    /// How long what is to be sent waits for the sync and the room list ([`LIST_PATIENCE`];
    /// shorter in tests).
    pub list_patience: Duration,
    /// The pauses before a message is tried again that failed for a reason that may pass, by the
    /// failures in a row in its room ([`outbox::PAUSES`]; shorter in tests).
    pub send_retry_pauses: &'static [Duration],
    /// The pauses before each try to get this device signed after the start, and before each
    /// question whether its keys, which the server had lost, have arrived
    /// ([`recovery::SIGN_PAUSES`]; shorter in tests).
    pub sign_pauses: &'static [Duration],
    /// How long the sync gets to tell of a change to the ignore list made here before the server
    /// is asked ([`safety::LOCAL_IGNORE_GRACE`]; shorter in tests).
    pub ignore_grace: Duration,
    /// How much longer the worker takes from the start of the sync until it listens to it.
    #[cfg(test)]
    pub start_takes: Duration,
    /// How much longer the owner of the send queues takes for each of its turns.
    #[cfg(test)]
    pub owner_takes: Duration,
    /// What becomes of the metadata of pictures a client of the agent channel sends: for
    /// `serve`, whose clients have no say in it (the `remove_picture_metadata` setting).
    /// The app says it with each of its files.
    pub metadata: Metadata,
}

impl WorkerOptions {
    /// The terminal app's: always with the queue, so that the setting turned on later
    /// in a session still fetches; `search_history` is the setting.
    pub fn app(secret_store: SecretStoreMode, search_history: bool) -> Self {
        Self {
            secret_store,
            back_pagination: true,
            search_history,
            recovery_hint: true,
            catch_messages: true,
            take_waited: true,
            sync_stall: SYNC_STALL,
            sync_patience: sync_retry::PATIENCE,
            list_patience: LIST_PATIENCE,
            send_retry_pauses: &outbox::PAUSES,
            sign_pauses: &recovery::SIGN_PAUSES,
            ignore_grace: safety::LOCAL_IGNORE_GRACE,
            #[cfg(test)]
            start_takes: Duration::ZERO,
            #[cfg(test)]
            owner_takes: Duration::ZERO,
            metadata: Metadata::Keep,
        }
    }

    /// `serve`'s, and most tests': no queue, no search history. A daemon bound to a
    /// room or two has no use for backfills of every room, nor for a search index, and
    /// has no screen to offer setting up recovery on.
    pub fn agent(secret_store: SecretStoreMode) -> Self {
        Self {
            secret_store,
            back_pagination: false,
            search_history: false,
            recovery_hint: false,
            catch_messages: false,
            take_waited: false,
            sync_stall: SYNC_STALL,
            sync_patience: sync_retry::PATIENCE,
            list_patience: LIST_PATIENCE,
            send_retry_pauses: &outbox::PAUSES,
            sign_pauses: &recovery::SIGN_PAUSES,
            ignore_grace: safety::LOCAL_IGNORE_GRACE,
            #[cfg(test)]
            start_takes: Duration::ZERO,
            #[cfg(test)]
            owner_takes: Duration::ZERO,
            metadata: Metadata::Keep,
        }
    }

    /// [`Self::agent`] as `serve` runs it: `metadata` is what the configuration says.
    #[cfg(not(target_family = "wasm"))]
    pub fn serve(secret_store: SecretStoreMode, metadata: Metadata) -> Self {
        Self {
            metadata,
            ..Self::agent(secret_store)
        }
    }
}

/// Starts the worker on the current tokio runtime using `SecretStoreMode::Auto`, with
/// `serve`'s options ([`WorkerOptions::agent`]).
#[allow(dead_code)]
pub fn spawn(paths: Paths) -> (MatrixHandle, crate::matrix::MatrixEventRx) {
    spawn_with(paths, WorkerOptions::agent(SecretStoreMode::Auto))
}

/// [`spawn`] with the app's options ([`WorkerOptions::app`]), for the tests of what the
/// app shows.
#[cfg(test)]
pub(crate) fn spawn_app(
    paths: Paths,
    search_history: bool,
) -> (MatrixHandle, crate::matrix::MatrixEventRx) {
    spawn_with(
        paths,
        WorkerOptions::app(SecretStoreMode::Auto, search_history),
    )
}

/// Unique prefix for a newly built SDK timeline so item ids never repeat across timelines.
pub(super) fn next_timeline_prefix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("t{n}-")
}

/// Count of live worker tasks currently running in the browser page.
#[cfg(target_family = "wasm")]
static ACTIVE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether at least one worker task is currently running in the browser page.
#[cfg(target_family = "wasm")]
pub fn has_active_worker() -> bool {
    ACTIVE_WORKERS.load(std::sync::atomic::Ordering::SeqCst) > 0
}

#[cfg(target_family = "wasm")]
struct WorkerActiveGuard;

#[cfg(target_family = "wasm")]
impl WorkerActiveGuard {
    fn enter() -> Self {
        ACTIVE_WORKERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}

#[cfg(target_family = "wasm")]
impl Drop for WorkerActiveGuard {
    fn drop(&mut self) {
        let prev = ACTIVE_WORKERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if prev == 1 && session::is_browser_panic_abandoned() {
            session::notify_crash_worker_stopped();
        }
    }
}

#[cfg(not(target_family = "wasm"))]
struct WorkerActiveGuard;

#[cfg(not(target_family = "wasm"))]
impl WorkerActiveGuard {
    fn enter() -> Self {
        Self
    }
}

#[cfg(target_family = "wasm")]
fn is_browser_write_fenced_any() -> bool {
    session::is_browser_write_fenced()
}

#[cfg(not(target_family = "wasm"))]
fn is_browser_write_fenced_any() -> bool {
    false
}

#[cfg(target_family = "wasm")]
fn is_browser_panic_abandoned_any() -> bool {
    session::is_browser_panic_abandoned()
}

#[cfg(not(target_family = "wasm"))]
fn is_browser_panic_abandoned_any() -> bool {
    false
}

#[cfg(target_family = "wasm")]
async fn wait_panic_abandon() {
    session::wait_browser_panic_abandon().await;
}

#[cfg(not(target_family = "wasm"))]
async fn wait_panic_abandon() {
    std::future::pending::<()>().await;
}

/// Starts the worker on the current tokio runtime with these options.
pub fn spawn_with(paths: Paths, options: WorkerOptions) -> (MatrixHandle, MatrixEventRx) {
    let (commands, command_rx) = unbounded_channel();
    let (events, event_rx) = matrix_event_channel();
    let fenced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fence_notify = std::sync::Arc::new(tokio::sync::Notify::new());
    let worker_fenced = std::sync::Arc::clone(&fenced);
    let worker_notify = std::sync::Arc::clone(&fence_notify);
    // (The page may have put it up before.)
    let fence_is_up = tokio::sync::watch::Sender::new(is_browser_write_fenced_any());
    let worker_fence_is_up = fence_is_up.clone();
    let active_guard = WorkerActiveGuard::enter();
    #[cfg(not(target_family = "wasm"))]
    let client_slot = ActiveClientSlot::default();
    #[cfg(not(target_family = "wasm"))]
    {
        let events_for_supervisor = events.clone();
        let store_dir = paths.store_dir();
        let worker_slot = client_slot.clone();
        let inner = rt::spawn(crate::crash::supervise_worker_task(async move {
            let _active_guard = active_guard;
            Worker {
                paths,
                options,
                commands: command_rx,
                events,
                fenced: worker_fenced,
                fence_notify: worker_notify,
                fence_is_up: worker_fence_is_up,
                ended: Ended::default(),
                client_slot: worker_slot,
            }
            .run()
            .await;
        }));
        rt::spawn(supervise_spawned_worker(
            inner,
            events_for_supervisor,
            async move { session::until_closed(&store_dir).await },
            || {
                // Tiny bounded libc write (~300 B to local data dir) right after worker
                // unwind; acceptable on the supervisor task.
                let _ = crate::crash::record_worker_panic();
            },
        ));
    }
    #[cfg(target_family = "wasm")]
    rt::spawn(async move {
        let _active_guard = active_guard;
        Worker {
            paths,
            options,
            commands: command_rx,
            events,
            fenced: worker_fenced,
            fence_notify: worker_notify,
            fence_is_up: worker_fence_is_up,
            ended: Ended::default(),
        }
        .run()
        .await;
    });
    (
        MatrixHandle {
            commands,
            fenced,
            fence_notify,
            fence_is_up,
            #[cfg(not(target_family = "wasm"))]
            client_slot,
        },
        event_rx,
    )
}

/// How long a crash's announcement waits at most for the files of the stores to close:
/// the wait's own bound and a second for its last look.
#[cfg(not(target_family = "wasm"))]
const SUPERVISOR_CLOSE_MOST: Duration = session::CLOSE_MOST.saturating_add(Duration::from_secs(1));

/// Awaits the inner worker task and, if it panicked, records the crash note and emits
/// [`MatrixEvent::WorkerCrashed`] after the worker (and its `Client`/SQLite stores) has
/// already finished unwinding (`A4-1`), `stores_closed` (the wait until the files of
/// the session's stores are closed, `true` once they are) has ended, and every answer
/// owed on `events` was given, or their bound has passed. A clean `Ok(())` exit closes
/// the channel silently.
#[cfg(not(target_family = "wasm"))]
async fn supervise_spawned_worker(
    inner: rt::JoinHandle<()>,
    events: crate::matrix::MatrixEventTx,
    stores_closed: impl Future<Output = bool> + Send,
    record_panic: impl FnOnce() + Send,
) {
    match inner.await {
        Ok(()) => {}
        Err(err) if err.is_panic() => {
            tracing::error!("matrix worker task panicked");
            record_panic();
            // The unwind dropped the session's client without closing it, and its stores'
            // files close on the blocking threads a moment later. The restart opens them
            // again (or sets them aside), so it waits for that, as every other end of a
            // session does before its stores are touched again (`session::close`). The
            // wait checks its deadline only between looks, and a look at a folder on a
            // mount that does not answer never returns: the crash is told regardless.
            // So it is once the work the unwind stopped has answered what it owed (the
            // runtime drops the tasks it aborted a moment later): the app gives back what
            // was not sent then, and reads no answer of this worker after.
            let (closed, given) = futures::join!(
                rt::timeout(SUPERVISOR_CLOSE_MOST, stores_closed),
                rt::timeout(SUPERVISOR_CLOSE_MOST, until_answers_given(&events)),
            );
            if !closed.unwrap_or(false) {
                tracing::warn!("the stores of a session that crashed were still open");
            }
            if given.is_err() {
                tracing::warn!("work of a session that crashed had not answered yet");
            }
            let _ = events.send(MatrixEvent::WorkerCrashed);
        }
        Err(_) => {}
    }
    drop(events);
}

/// Waits until every answer owed on `events` was given ([`Owed`]).
#[cfg(not(target_family = "wasm"))]
async fn until_answers_given(events: &crate::matrix::MatrixEventTx) {
    while events.answers_owed() > 0 {
        rt::sleep(Duration::from_millis(10)).await;
    }
}

/// The browser's, right after the login screen was asked for: what a login by the
/// browser that came back without a session left for it (`MatrixEvent::BrowserLoginBack`),
/// and the login that starts again by itself after the token endpoint's
/// `invalid_client` (once), for the login screen (`reauth` false) or the login again.
#[cfg(target_family = "wasm")]
fn browser_login_back(events: &crate::matrix::MatrixEventTx, reauth: bool) -> Option<MatrixCmd> {
    let (homeserver, restart) = session::take_back(reauth);
    if homeserver.is_some() || restart.is_some() {
        let _ = events.send(MatrixEvent::BrowserLoginBack {
            homeserver,
            again: restart.is_some(),
        });
    }
    restart
}

#[cfg(not(target_family = "wasm"))]
fn browser_login_back(_events: &crate::matrix::MatrixEventTx, _reauth: bool) -> Option<MatrixCmd> {
    None
}

/// The browser's: a note of a logout for the login screen after the reload that follows
/// (`OsRequest::Reload`). Natively the login screen comes without one.
#[cfg(target_family = "wasm")]
fn keep_note_over_reload(note: &str) {
    session::keep_note(note);
}

#[cfg(not(target_family = "wasm"))]
fn keep_note_over_reload(_note: &str) {}

/// The browser's: before the server is told of a logout, the record and the stores'
/// passphrase go (the client holds its token in memory), so that a page closed meanwhile
/// does not keep the session. Natively the session's files go after: the client uses
/// them until it is done.
#[cfg(target_family = "wasm")]
async fn before_logout(paths: &Paths, target: &ReauthTarget) {
    session::drop_before_logout(paths, target).await;
}

#[cfg(not(target_family = "wasm"))]
async fn before_logout(_paths: &Paths, _target: &ReauthTarget) {}

/// A session that ends here (but at quitting): natively its stores are closed, and their
/// files, before what comes next touches them (`session::close`): a logout deletes
/// them, a login sets them aside, a restore opens them again.
#[cfg(not(target_family = "wasm"))]
async fn end_session(paths: &Paths, active: session::ActiveSession) {
    session::close(paths, active).await;
}

/// The browser's: the SDK keeps its databases open until the page goes, and nothing
/// here moves or deletes them while it does (`session::clear`).
#[cfg(target_family = "wasm")]
async fn end_session(_paths: &Paths, active: session::ActiveSession) {
    drop(active);
}

/// A session that ends for good, whose stores and search index are deleted next (a
/// logout, an expired session): natively as [`end_session`], and its search index is
/// closed too and its rooms' folders deleted (`session::close_for_good`).
#[cfg(not(target_family = "wasm"))]
async fn end_session_for_good(paths: &Paths, active: session::ActiveSession) {
    session::close_for_good(paths, active).await;
}

/// The browser's, as [`end_session`].
#[cfg(target_family = "wasm")]
async fn end_session_for_good(_paths: &Paths, active: session::ActiveSession) {
    drop(active);
}

/// Before a logout deletes the folders of a session that [`end_session`] closed, but
/// not for good, while the SDK's own tasks may still hold its client (a logout during
/// the drop fence of a restart). With the client goes the index of each room it opened,
/// which writes into the room's folder whenever it is given events; the folder would
/// then be made again, or stay half deleted. So, as at any other logout
/// (`session::close_for_good`), the index is closed through that hold and its rooms'
/// folders deleted; then the hold is waited for (at most `wait`), and the index's
/// files.
#[cfg(not(target_family = "wasm"))]
async fn close_held_index_for_good(
    paths: &Paths,
    weak_client: &matrix_sdk::WeakClient,
    wait: Duration,
) {
    if let Some(client) = weak_client.get() {
        session::clear_index(&client).await;
    }
    if !wait_weak_client_dropped(|| weak_client.get().is_some(), wait).await {
        tracing::warn!("the client of a session that ended was still held at logout");
    }
    if !session::until_closed(&paths.search_dir()).await {
        tracing::warn!("the search index of a session that ended was still open");
    }
}

/// The browser's: it keeps no search index (the SDK's search is built natively only);
/// the hold is waited for, as natively.
#[cfg(target_family = "wasm")]
async fn close_held_index_for_good(
    _paths: &Paths,
    weak_client: &matrix_sdk::WeakClient,
    wait: Duration,
) {
    if !wait_weak_client_dropped(|| weak_client.get().is_some(), wait).await {
        tracing::warn!("the client of a session that ended was still held at logout");
    }
}

/// What came of waiting on the login screen.
enum LoginNext {
    /// A login: its session, and a note for the user if there is one.
    Session(Box<session::ActiveSession>, Option<String>),
    /// "Try again" after a start that could not open the saved session.
    Retry,
}

/// Said when a login is asked for on a start blocked by a newer matrix-rat's session.
const NEWER_NO_LOGIN: &str = "This profile was last used by a newer matrix-rat: use that \
     version (or a newer one). This one changes nothing here.";

enum SessionEnd {
    Shutdown,
    /// Session ownership was lost (takeover after freeze or fatal JS trap): exit without
    /// writing drafts, uploads, tokens, or search-dir pruning (`H1` / `M1`).
    Abandoned,
    /// The server no longer accepts our token.
    Expired,
    /// The server rejected the token with `soft_logout = true`; keep device & store.
    SoftLogout,
    /// The user asked to log out.
    LoggedOut,
}

/// What a change of the session means for it: `Some` ends it. Once the client has
/// dropped its end of the changes, they are not listened to any more (`open` turns
/// false): a closed channel answers at once, every time, and the session's loop would
/// spin.
fn on_session_change(
    change: Result<SessionChange, tokio::sync::broadcast::error::RecvError>,
    open: &mut bool,
) -> Option<SessionEnd> {
    use tokio::sync::broadcast::error::RecvError;
    match change {
        Ok(SessionChange::UnknownToken(info)) => {
            tracing::warn!(
                soft_logout = info.soft_logout,
                "the server no longer accepts this session"
            );
            Some(if info.soft_logout {
                SessionEnd::SoftLogout
            } else {
                SessionEnd::Expired
            })
        }
        // Saving is the token saver's job.
        Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_)) => None,
        Err(RecvError::Closed) => {
            *open = false;
            None
        }
    }
}

enum PendingAuth {
    Fresh {
        reason: Option<String>,
    },
    /// The saved session could not be opened: the login screen offers to try again.
    Blocked(auth::Blocked),
    Reauth {
        target: ReauthTarget,
        passphrase: String,
        in_keyring: bool,
        /// See [`session::RestoreOutcome::NeedReauth`].
        keyring_profile: Option<String>,
        reason: String,
        /// The client of the session that just ended softly: closed, not for good, and
        /// the SDK's own tasks may hold it a while longer. A logout from the form closes
        /// its search index through that hold before the folders go.
        held: Option<matrix_sdk::WeakClient>,
    },
}

struct Worker {
    paths: Paths,
    /// `search_history` follows [`MatrixCmd::SearchHistory`], in a session and out.
    options: WorkerOptions,
    commands: UnboundedReceiver<MatrixCmd>,
    events: crate::matrix::MatrixEventTx,
    fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fence_notify: std::sync::Arc<tokio::sync::Notify>,
    /// Whether the fence is up, for everyone who waits for it with an [`Unfenced`].
    fence_is_up: tokio::sync::watch::Sender<bool>,
    /// The session that the server ended last.
    ended: Ended,
    #[cfg(not(target_family = "wasm"))]
    client_slot: ActiveClientSlot,
}

impl Worker {
    fn is_fenced(&self) -> bool {
        self.fenced.load(std::sync::atomic::Ordering::SeqCst) || is_browser_write_fenced_any()
    }

    /// The worker is abandoned: nothing of it may write any more, nor send.
    fn put_fence_up(&self) {
        fence::put_up(&self.fenced, &self.fence_is_up);
    }

    fn emit(&self, event: MatrixEvent) {
        let _ = self.events.send(event);
    }

    async fn run(mut self) {
        let mut pending: Option<PendingAuth> = None;
        loop {
            if is_browser_panic_abandoned_any() {
                return;
            }
            let auth = match pending.take() {
                Some(step) => Some(step),
                None => {
                    // The restore registers its `Client` in the slot as soon as it is
                    // built, so the drop fence sees it even if what follows fails.
                    #[cfg(not(target_family = "wasm"))]
                    let restoring = session::restore_tracked(
                        &self.paths,
                        &self.options,
                        Some(&self.client_slot),
                    );
                    #[cfg(target_family = "wasm")]
                    let restoring = session::restore(&self.paths, &self.options);
                    let restored = tokio::select! {
                        biased;
                        () = wait_panic_abandon() => return,
                        outcome = restoring => outcome,
                    };
                    match restored {
                        session::RestoreOutcome::Restored(active) => {
                            let res = self.run_active_session(active, None, &mut pending).await;
                            if !res {
                                return;
                            }
                            continue;
                        }
                        // A login by the browser that came back.
                        #[cfg(target_family = "wasm")]
                        session::RestoreOutcome::LoggedIn { session, notice } => {
                            self.emit(MatrixEvent::NewLogin);
                            if !self.run_active_session(session, notice, &mut pending).await {
                                return;
                            }
                            continue;
                        }
                        // A session restored with something to say.
                        session::RestoreOutcome::Running { session, notice } => {
                            if !self.run_active_session(session, notice, &mut pending).await {
                                return;
                            }
                            continue;
                        }
                        session::RestoreOutcome::NoSession => {
                            Some(PendingAuth::Fresh { reason: None })
                        }
                        session::RestoreOutcome::NeedReauth {
                            target,
                            passphrase,
                            in_keyring,
                            keyring_profile,
                            reason,
                        } => Some(PendingAuth::Reauth {
                            target,
                            passphrase,
                            in_keyring,
                            keyring_profile,
                            reason: reason.unwrap_or_else(|| {
                                "Your previous session expired. Log in again to keep this device and its verification.".to_owned()
                            }),
                            held: None,
                        }),
                        session::RestoreOutcome::Blocked(blocked) => {
                            Some(PendingAuth::Blocked(blocked))
                        }
                        #[cfg(target_family = "wasm")]
                        session::RestoreOutcome::Note(note) => {
                            Some(PendingAuth::Fresh { reason: Some(note) })
                        }
                    }
                }
            };

            let (active, post_notice) = match auth {
                Some(PendingAuth::Fresh { reason }) => {
                    self.emit(MatrixEvent::NeedLogin { reason });
                    let first = browser_login_back(&self.events, false);
                    match self.wait_for_login(None, None, None, first).await {
                        None => return,
                        Some(LoginNext::Session(active, notice)) => (*active, notice),
                        Some(LoginNext::Retry) => continue,
                    }
                }
                Some(PendingAuth::Blocked(blocked)) => {
                    let hold = blocked.hold;
                    self.emit(MatrixEvent::Blocked {
                        hold,
                        reason: blocked.reason,
                    });
                    // No login on a newer matrix-rat's profile: what a login by the
                    // browser left for the login screen stays for the build that opens it.
                    let first = if hold == Hold::Newer {
                        None
                    } else {
                        browser_login_back(&self.events, false)
                    };
                    match self.wait_for_login(None, None, Some(hold), first).await {
                        None => return,
                        Some(LoginNext::Session(active, notice)) => (*active, notice),
                        // The restore again, from the start.
                        Some(LoginNext::Retry) => continue,
                    }
                }
                Some(PendingAuth::Reauth {
                    target,
                    passphrase,
                    in_keyring,
                    keyring_profile,
                    reason,
                    held,
                }) => {
                    self.emit(MatrixEvent::NeedReauth {
                        target: target.clone(),
                        reason,
                    });
                    // After it (the screen starts its session anew): the form's "Log out"
                    // deletes these too, and says so.
                    let earlier = session::own_earlier_stores(&self.paths, &target.user_id).await;
                    self.emit(MatrixEvent::EarlierStores(earlier));
                    // And what waits to be sent. (A daemon has no form.)
                    if self.options.take_waited {
                        let (paths, events) = (&self.paths, &self.events);
                        Queued::tell_of_ended(paths, &passphrase, &self.fenced, events).await;
                    }
                    let first = browser_login_back(&self.events, true);
                    match self
                        .wait_for_login(
                            Some((target, passphrase, in_keyring, keyring_profile)),
                            held,
                            None,
                            first,
                        )
                        .await
                    {
                        None => return,
                        Some(LoginNext::Session(active, notice)) => (*active, notice),
                        Some(LoginNext::Retry) => continue,
                    }
                }
                None => unreachable!(),
            };
            // Every way to here is a login.
            self.emit(MatrixEvent::NewLogin);
            if !self
                .run_active_session(active, post_notice, &mut pending)
                .await
            {
                return;
            }
        }
    }

    /// Runs one authenticated session to completion. Returns `false` if the worker should stop.
    async fn run_active_session(
        &mut self,
        active: session::ActiveSession,
        post_notice: Option<String>,
        pending: &mut Option<PendingAuth>,
    ) -> bool {
        self.run_active_session_with_delays(
            active,
            post_notice,
            pending,
            Duration::from_secs(5),
            Duration::from_secs(3),
        )
        .await
    }

    async fn run_active_session_with_delays(
        &mut self,
        active: session::ActiveSession,
        post_notice: Option<String>,
        pending: &mut Option<PendingAuth>,
        retry_delay: Duration,
        fence_timeout: Duration,
    ) -> bool {
        #[cfg(not(target_family = "wasm"))]
        self.client_slot.set(&active.client);
        self.ended = Ended::default();
        // Rooms left in this session, which a late sync answer must not bring back.
        let left = left::LeftRooms::default();
        let token_writes = TokenWrites::default();
        let outcome = self
            .run_session(&active, post_notice, &left, &token_writes)
            .await;
        // Before the session file is marked, forgotten, deleted or read again below.
        token_writes.end().await;
        match outcome {
            Ok(SessionEnd::Shutdown) => {
                let joined = search::joined_room_ids(&active.client, &left);
                drop(active);
                search::prune_search_dir_off_loop(&self.paths.search_dir(), joined).await;
                return false;
            }
            Ok(SessionEnd::Abandoned) => {
                drop(active);
                return false;
            }
            Ok(SessionEnd::SoftLogout) => {
                self.ended.note(&active);
                let (auth, marked) = self.end_soft_logout(active, &left).await;
                self.ended.gives_drafts = marked;
                *pending = Some(auth);
            }
            Ok(SessionEnd::Expired) => {
                self.ended.note(&active);
                let target = active.target.clone();
                end_session_for_good(&self.paths, active).await;
                self.ended.gives_drafts = session::forget(&self.paths, Some(&target)).await;
                *pending = Some(PendingAuth::Fresh {
                    reason: Some("Your session has expired. Please log in again.".to_owned()),
                });
            }
            Ok(SessionEnd::LoggedOut) => return self.log_out(active, pending).await,
            Err(err) => {
                let target = active.target.clone();
                // Track a weak handle to the outgoing `Client` on BOTH native and wasm32
                // so the A4-4 retry path never opens a second `Client` over the same
                // SQLite/IndexedDB stores while a stuck `SyncService` task still holds a
                // strong clone.
                let weak_client = active.client.downgrade();
                tracing::error!(why = %crate::logsafe::kind_any(&err), "session failed");
                self.emit(MatrixEvent::SessionRestarting);
                self.emit(MatrixEvent::Error(format!("{err:#}")));
                // Keep the session on disk: this may be a temporary problem.
                // Try again shortly, unless told to stop or log out first (`A4-4`). The
                // session is closed once that is known, and always before its stores are
                // touched again: for good before a logout deletes them, as at any logout.
                if is_browser_panic_abandoned_any() {
                    drop(active);
                    return false;
                }
                match wait_session_error_retry(
                    &mut self.commands,
                    &mut self.options.search_history,
                    &self.events,
                    retry_delay,
                )
                .await
                {
                    ErrorRetryAction::Retry => {
                        end_session(&self.paths, active).await;
                        // Never open a second `Client` on the same SingleProcess SQLite /
                        // IndexedDB stores if an old background task still holds a strong
                        // clone. Keep polling commands during the fence so `Shutdown`/`Logout`
                        // take effect immediately.
                        match wait_client_drop_fence(
                            || weak_client.get().is_some(),
                            &mut self.commands,
                            &mut self.options.search_history,
                            &self.events,
                            fence_timeout,
                        )
                        .await
                        {
                            FenceOutcome::Dropped => {}
                            FenceOutcome::Shutdown => return false,
                            FenceOutcome::Logout => {
                                // Closed already, but not for good.
                                close_held_index_for_good(
                                    &self.paths,
                                    &weak_client,
                                    Duration::from_secs(3),
                                )
                                .await;
                                session::clear(&self.paths, Some(&target)).await;
                                keep_note_over_reload(auth::LOGGED_OUT_UNTOLD);
                                self.emit(MatrixEvent::LoggedOut);
                                *pending = Some(PendingAuth::Fresh {
                                    reason: Some(auth::LOGGED_OUT_UNTOLD.to_owned()),
                                });
                            }
                            FenceOutcome::TimedOut => {
                                tracing::error!(
                                    "previous Client still alive after session error; refusing to open a second Client on the same stores"
                                );
                                self.emit(MatrixEvent::WorkerNeedsRestart);
                                return false;
                            }
                        }
                    }
                    ErrorRetryAction::Shutdown => {
                        end_session(&self.paths, active).await;
                        return false;
                    }
                    ErrorRetryAction::Abandon => {
                        drop(active);
                        return false;
                    }
                    ErrorRetryAction::Logout => {
                        end_session_for_good(&self.paths, active).await;
                        session::clear(&self.paths, Some(&target)).await;
                        keep_note_over_reload(auth::LOGGED_OUT_UNTOLD);
                        self.emit(MatrixEvent::LoggedOut);
                        *pending = Some(PendingAuth::Fresh {
                            reason: Some(auth::LOGGED_OUT_UNTOLD.to_owned()),
                        });
                    }
                }
            }
        }
        true
    }

    /// Whether the session is this page's, asked right before what cannot be taken back. While
    /// the write fence is up (the page is frozen) nobody knows, and this waits for what the
    /// page says once it runs again: that the fence is down, or that another tab has the
    /// session. A page that ends before that leaves the session alone.
    async fn session_is_ours(&mut self) -> bool {
        while self.is_fenced() {
            let next = tokio::select! {
                () = wait_panic_abandon() => return false,
                next = self.commands.recv() => next,
            };
            if matches!(next, Some(MatrixCmd::Abandon | MatrixCmd::Shutdown) | None) {
                return false;
            }
        }
        true
    }

    /// The user's logout, once the session's work has stopped: at the server, then here, and
    /// neither for a session that another tab has taken over. Returns `false` if the worker
    /// should stop, as [`Self::run_active_session`].
    async fn log_out(
        &mut self,
        active: session::ActiveSession,
        pending: &mut Option<PendingAuth>,
    ) -> bool {
        if !self.session_is_ours().await {
            drop(active);
            return false;
        }
        let target = active.target.clone();
        let mut reason = None;
        before_logout(&self.paths, &target).await;
        // Tell the server, but log out here even if it cannot be reached.
        match rt::timeout(Duration::from_secs(10), active.client.logout()).await {
            Ok(Ok(())) => {}
            outcome => {
                let why = match &outcome {
                    Ok(Err(err)) => crate::logsafe::kind(err),
                    _ => crate::logsafe::TIMED_OUT,
                };
                tracing::warn!(%why, "could not log out on the server");
                reason = Some(auth::LOGGED_OUT_UNTOLD.to_owned());
            }
        }
        // Closed before they are deleted: what still used them would make a
        // database again in the folder being deleted, or a room's index.
        end_session_for_good(&self.paths, active).await;
        session::clear(&self.paths, Some(&target)).await;
        if let Some(note) = &reason {
            keep_note_over_reload(note);
        }
        self.emit(MatrixEvent::LoggedOut);
        *pending = Some(PendingAuth::Fresh { reason });
        true
    }

    /// A session the server ended softly (its device may log in again): recorded as
    /// such, closed (not for good: a login again opens its stores again), and the
    /// folders of the rooms it left pruned from the search index; then what the
    /// re-authenticate form waits with, and whether it could be recorded.
    async fn end_soft_logout(
        &self,
        active: session::ActiveSession,
        left: &left::LeftRooms,
    ) -> (PendingAuth, bool) {
        let target = active.target.clone();
        let passphrase = active.passphrase.clone();
        let in_keyring = active.in_keyring;
        let keyring_profile = active.keyring_profile.clone().filter(|_| in_keyring);
        let marked = session::mark_soft_logout(&self.paths, &active).await;
        if let Err(err) = &marked {
            tracing::warn!(why = %crate::logsafe::kind_any(err), "could not record soft logout state");
        }
        // (A page that may not write any more records nothing, and that is no error.)
        let marked = marked.is_ok() && !self.is_fenced();
        let joined = search::joined_room_ids(&active.client, left);
        let held = active.client.downgrade();
        end_session(&self.paths, active).await;
        search::prune_search_dir_off_loop(&self.paths.search_dir(), joined).await;
        let auth = PendingAuth::Reauth {
            target,
            passphrase,
            in_keyring,
            keyring_profile,
            reason: "Your session expired (soft logout). Log in again to keep this device and its verification.".to_owned(),
            held: Some(held),
        };
        (auth, marked)
    }

    /// Handles login (and soft-logout re-authentication) commands until one succeeds,
    /// starting with `first` if given (the browser's login started again by itself).
    /// Returns the active session and any non-fatal warning notice, or (after a start
    /// that was `blocked`) the user's "Try again"; `None` means shut down. A start
    /// blocked by a newer matrix-rat's session takes no login: it would set that aside.
    /// It waits on the login screen (or the re-authenticate form, with `reauth`, and the
    /// client of the session that ended softly, `held`) for a login, or what else ends
    /// the wait.
    async fn wait_for_login(
        &mut self,
        mut reauth: Option<(ReauthTarget, String, bool, Option<String>)>,
        held: Option<matrix_sdk::WeakClient>,
        blocked: Option<Hold>,
        mut first: Option<MatrixCmd>,
    ) -> Option<LoginNext> {
        let Worker {
            paths,
            options,
            commands,
            events,
            fenced,
            ended,
            #[cfg(not(target_family = "wasm"))]
            client_slot,
            ..
        } = self;
        loop {
            if is_browser_panic_abandoned_any() {
                return None;
            }
            let next = match first.take() {
                Some(request) => request,
                None => tokio::select! {
                    biased;
                    () = wait_panic_abandon() => return None,
                    cmd = commands.recv() => cmd?,
                },
            };
            let request = match next {
                MatrixCmd::Shutdown | MatrixCmd::Abandon => return None,
                // The setting holds for the next session.
                MatrixCmd::SearchHistory { enabled } => {
                    options.search_history = enabled;
                    continue;
                }
                MatrixCmd::RetryRestore if blocked.is_some() => return Some(LoginNext::Retry),
                MatrixCmd::LoginPassword { .. }
                | MatrixCmd::LoginBrowser { .. }
                | MatrixCmd::LoginQr { .. }
                | MatrixCmd::ReauthPassword { .. }
                | MatrixCmd::ReauthBrowser
                    if blocked == Some(Hold::Newer) =>
                {
                    let _ = events.send(MatrixEvent::LoginFailed(NEWER_NO_LOGIN.to_owned()));
                    continue;
                }
                // It is not dropped when it is stopped, as the others are: it may have a
                // device to log out and a folder to delete.
                #[cfg(not(target_family = "wasm"))]
                MatrixCmd::LoginQr {
                    request,
                    homeserver,
                } if reauth.is_none() => {
                    match log_in_by_code(
                        paths,
                        options,
                        commands,
                        events,
                        client_slot,
                        request,
                        &homeserver,
                    )
                    .await
                    {
                        ByCode::LoggedIn(active) => {
                            client_slot.set(&active.client);
                            return Some(LoginNext::Session(active, None));
                        }
                        ByCode::Ended => continue,
                        ByCode::Closing => return None,
                    }
                }
                // Not in the browser app, and not to renew a session: it makes a new
                // device.
                MatrixCmd::LoginQr { request, .. } => {
                    let step = QrLoginStep::Ended {
                        end: QrLoginEnd::NotOffered,
                        left: Left::Nothing,
                    };
                    let _ = events.send(MatrixEvent::LoginQr { request, step });
                    continue;
                }
                request @ (MatrixCmd::LoginPassword { .. }
                | MatrixCmd::LoginBrowser { .. }
                | MatrixCmd::ReauthPassword { .. }
                | MatrixCmd::ReauthBrowser) => request,
                // "Log out" on the re-authenticate form: the session that waits for a
                // login again goes, here only (its token no longer works, so the server
                // cannot be told); then the login screen, as after any logout.
                MatrixCmd::Logout => {
                    if let Some((target, ..)) = reauth.take() {
                        // It was closed, but not for good: its search index is closed
                        // before the folders go, through what may still hold its client.
                        if let Some(held) = &held {
                            close_held_index_for_good(paths, held, Duration::from_secs(3)).await;
                        }
                        session::clear(paths, Some(&target)).await;
                        *ended = Ended::default();
                        keep_note_over_reload(auth::LOGGED_OUT_EXPIRED);
                        let _ = events.send(MatrixEvent::LoggedOut);
                        let _ = events.send(MatrixEvent::NeedLogin {
                            reason: Some(auth::LOGGED_OUT_EXPIRED.to_owned()),
                        });
                    }
                    continue;
                }
                // A message or files: there is no session to send them in, and they
                // go back to their conversation.
                command @ (MatrixCmd::Send { .. }
                | MatrixCmd::Edit { .. }
                | MatrixCmd::SendFiles { .. }
                | MatrixCmd::BigUpload(BigUploadCmd::Start { .. })
                | MatrixCmd::InThread { .. }) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                    continue;
                }
                MatrixCmd::KeepDrafts { user_id, drafts } => {
                    let places = ended.keep(paths, &user_id, drafts, fenced).await;
                    if places.is_empty() {
                        continue;
                    }
                    let _ = events.send(MatrixEvent::DraftsKept { user_id, places });
                    // What the form's "Log out" loses was counted before the store had these.
                    if let Some((_, passphrase, ..)) =
                        reauth.as_ref().filter(|_| options.take_waited)
                    {
                        Queued::tell_of_ended(paths, passphrase, fenced, events).await;
                    }
                    continue;
                }
                // No login is under way that they could be for, and nothing to try again.
                MatrixCmd::CancelLogin
                | MatrixCmd::LoginQrDigits { .. }
                | MatrixCmd::RetryRestore => continue,
                // Anything else was meant for a session that has ended.
                command => {
                    if command.home() == Home::Login {
                        command.has_no_arm();
                    }
                    continue;
                }
            };
            // A copy: the setting may change while the login goes on.
            let login_options = *options;
            // Thin adapter for `session::login_browser` / `reauth_browser` (keeps
            // `session.rs` and `auth/browser.rs` untouched while forwarding the single
            // `BrowserLoginUrl` event onto the coalescing `MatrixEventTx`).
            let (oauth_tx, oauth_rx) = unbounded_channel::<MatrixEvent>();
            let saving = saving::Saving::default();
            let login = async {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "filtered to login and reauth commands immediately above"
                )]
                match &request {
                    MatrixCmd::LoginPassword {
                        homeserver,
                        username,
                        password,
                    } => {
                        #[cfg(not(target_family = "wasm"))]
                        let s = session::login_password_tracked(
                            paths,
                            homeserver,
                            username,
                            password,
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let s = session::login_password(
                            paths,
                            homeserver,
                            username,
                            password,
                            &login_options,
                            &saving,
                        )
                        .await?;
                        Ok((s, None))
                    }
                    MatrixCmd::LoginBrowser { homeserver } => {
                        #[cfg(not(target_family = "wasm"))]
                        let s = session::login_browser_tracked(
                            paths,
                            homeserver,
                            &oauth_tx,
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let s =
                            session::login_browser(paths, homeserver, &oauth_tx, &login_options)
                                .await?;
                        Ok((s, None))
                    }
                    MatrixCmd::ReauthPassword { password } => {
                        let Some((target, passphrase, in_keyring, keyring_profile)) =
                            reauth.as_ref()
                        else {
                            anyhow::bail!(
                                "session is not awaiting re-authentication; please log in again"
                            );
                        };
                        #[cfg(not(target_family = "wasm"))]
                        let outcome = session::reauth_password_tracked(
                            paths,
                            target,
                            password,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let outcome = session::reauth_password(
                            paths,
                            target,
                            password,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            &saving,
                        )
                        .await?;
                        let notice = (!outcome.kept_device).then(|| {
                            "Server issued a new device ID; started a fresh local store.".to_owned()
                        });
                        Ok((outcome.session, notice))
                    }
                    MatrixCmd::ReauthBrowser => {
                        let Some((target, passphrase, in_keyring, keyring_profile)) =
                            reauth.as_ref()
                        else {
                            anyhow::bail!(
                                "session is not awaiting re-authentication; please log in again"
                            );
                        };
                        #[cfg(not(target_family = "wasm"))]
                        let outcome = session::reauth_browser_tracked(
                            paths,
                            target,
                            &oauth_tx,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let outcome = session::reauth_browser(
                            paths,
                            target,
                            &oauth_tx,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                        )
                        .await?;
                        let notice = (!outcome.kept_device).then(|| {
                            "Server issued a new device ID; started a fresh local store.".to_owned()
                        });
                        Ok((outcome.session, notice))
                    }
                    _ => unreachable!("filtered above"),
                }
            };
            let through = saving::see_through(
                login,
                &saving,
                saving::CLOSING_MOST,
                oauth_rx,
                commands,
                events,
                options,
            );
            match through.await {
                saving::Through::Ended(Ok((active, notice))) => {
                    #[cfg(not(target_family = "wasm"))]
                    client_slot.set(&active.client);
                    return Some(LoginNext::Session(Box::new(active), notice));
                }
                saving::Through::Ended(Err(err)) => {
                    tracing::warn!(why = %crate::logsafe::kind_any(&err), "login failed");
                    let _ = events.send(MatrixEvent::LoginFailed(saving.words(&err)));
                }
                // By the user: nothing to report.
                saving::Through::Stopped => {}
                saving::Through::Closing(saved) => {
                    // It is there at the next start.
                    if let Some((active, _)) = saved {
                        end_session(paths, active).await;
                    }
                    return None;
                }
            }
        }
    }

    async fn run_session(
        &mut self,
        active: &session::ActiveSession,
        post_notice: Option<String>,
        left: &left::LeftRooms,
        token_writes: &TokenWrites,
    ) -> Result<SessionEnd> {
        let client = &active.client;
        let passphrase = active.passphrase.as_str();
        let in_keyring = active.in_keyring;
        let keyring_profile = active.keyring_profile.as_deref();
        let user_id = client
            .user_id()
            .ok_or_else(|| anyhow!("logged in without a user id"))?
            .to_string();

        // Refreshed tokens replace the old ones on the server at once, so they must
        // reach the disk at once too: a session file with a used-up refresh token logs
        // the user out at the next start. Listening begins before the first request
        // (the very first sync usually refreshes), in a task of its own so that no slow
        // step of the main loop can delay a save.
        let mut session_changes = client.subscribe_to_session_changes();
        let mut session_open = true;
        // Supervised in a set that aborts on drop: it holds the client, and a session
        // that fails to start (an early return below) must not leave it running. If it
        // panics, `run_session`'s loop observes it and respawns with bounded backoff,
        // saving once immediately on recovery so no rotated token is lost (`A4-5`), while
        // preserving H1's async off-thread save, retry timer, and `SessionSaved` notice.
        // The write fence, once down, asks it for the save that was put off
        // (`MatrixHandle::disarm_write_fence`): tokens refreshed while the page was frozen
        // were not written.
        let mut token_saver = {
            let client = client.clone();
            let saving = TokenSave {
                paths: self.paths.clone(),
                client: client.clone(),
                passphrase: zeroize::Zeroizing::new(passphrase.to_owned()),
                in_keyring,
                keyring_profile: keyring_profile.map(str::to_owned),
                writes: token_writes.clone(),
            };
            let fenced = std::sync::Arc::clone(&self.fenced);
            let events = self.events.clone();
            let again = Unfenced::of(&self.fence_is_up);
            crate::reply_guard::SupervisedTask::new("session::token_saver", move |set, save_now| {
                let changes = client.subscribe_to_session_changes();
                let saving = saving.clone();
                let events = events.clone();
                let fenced = std::sync::Arc::clone(&fenced);
                set.spawn(keep_tokens_saved_with_initial(
                    changes,
                    save_now,
                    again.clone(),
                    move || {
                        let saving = saving.clone();
                        let fenced = std::sync::Arc::clone(&fenced);
                        save_unless_fenced(
                            move || {
                                fenced.load(std::sync::atomic::Ordering::SeqCst)
                                    || is_browser_write_fenced_any()
                            },
                            saving.save(),
                        )
                    },
                    move |saved| {
                        let _ = events.send(MatrixEvent::SessionSaved(saved));
                    },
                    TOKENS_RETRY,
                ));
            })
        };

        // Without the SDK's offline mode: that starts the sync again the moment the server
        // answers `/versions`, as often as it fails (`sync_retry`; on the iPhone it failed in
        // the event cache each time, see `event_cache_failed`). The sync ends with an
        // error instead, and the loop below starts it again when `sync_retry` says.
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; SyncService holds JS handles that are not Send, while natively the Arc is shared with the cancellable sync-op task"
            )
        )]
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .with_room_list_timeline_limit(20)
                .build()
                .await
                .sdk_context("could not set up sync")?,
        );
        // Works out which rooms may send, and turns their send queues on and off. Nobody else
        // does. Everything that has to do with sending is told to it: see `outbox`. From here on
        // nothing goes out, not even what waited from before, until it begins below.
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let (patience, pauses) = (self.options.list_patience, self.options.send_retry_pauses);
        let manner = outbox::Manner::new(patience, pauses);
        #[cfg(all(test, not(target_family = "wasm")))]
        let manner = manner.that_takes(self.options.owner_takes);
        let fence_is_up = self.fence_is_up.subscribe();
        let keeper = outbox::Keeper::new(client.clone(), fence_is_up, self.events.clone(), manner);
        let mut keeper = Box::new(Box::pin(keeper).await);
        // When the sync was last started: a stop waits a moment after it (`stop_sync`).
        let sync_started = SyncStarted::telling(keeper.outbox());
        let mut sync_seen = outbox::SyncSeen::new(keeper.outbox(), sync_started.clone());
        // Ensures `sync.stop()` still runs if `run_session` exits early (`?`) or unwinds
        // on panic, so `SyncService`'s background tasks drop their strong `Client` clones
        // instead of becoming zombies over the SingleProcess SQLite stores.
        let mut sync_guard = SyncStopGuard::new(sync.clone(), sync_started.clone());
        let mut sync_ops = SyncOpRunner::default();
        // When the sync is started again after it failed, what the bar says meanwhile, and
        // whether it says that no answer comes, while it runs.
        let mut retry = sync_retry::Retry::new(self.options.sync_patience);
        // Its last failure, as the app was told.
        let mut trouble: Option<SyncTrouble> = None;
        // The rooms the store has as joined before the sync brings any, to be checked
        // against the server's list once the first sync is in (a room left in an earlier
        // session can look joined, see `left`).
        let mut start_check = left::StartCheck::new(client);
        // Before the start: a subscriber only reports what changes after it was made, and
        // the service can end at once (a token the server no longer takes, see
        // `token_rejected`). Made here, the loop below sees whatever state it reached.
        let mut sync_state = sync_states(&sync);
        // Before the start as well, so that the member events of the first responses are
        // not missed; they wait in the channel until `people::follow_members` reads them.
        let room_updates = client.subscribe_to_all_room_updates();
        let bridge_updates = client.subscribe_to_all_room_updates();
        // Before the start too: a late answer of the first ones can make a room the account
        // is in look invited (`still_joined`).
        let still_joined_updates = client.subscribe_to_all_room_updates();
        // And who came to a room or went from it is in the first ones above all.
        let late_member_updates = client.subscribe_to_all_room_updates();
        let late_members = late_members::LateMembers::new(
            std::sync::Arc::clone(&self.fenced),
            sync.room_list_service(),
        )
        .telling(keeper.outbox(), client);
        let late_devices =
            late_devices::LateDevices::new(active.crypto.clone(), self.fenced.clone());
        // What does not go through the send queue asks here before it goes out.
        let door = direct::Door::new(
            keeper.outbox(),
            late_members.clone(),
            late_devices.clone(),
            left.clone(),
        );
        let people_to_ask = outbox::People {
            client: client.clone(),
            devices: late_devices,
            door: door.clone(),
        };
        // Before `sync.start()` so to-device decryption failures in the very first sync
        // response are observed and can repair a wedged 1-to-1 Olm session.
        let unwedge = unwedge::Unwedge::start(client.clone()).await;
        // An answer of the server taken in. One listener for the whole session, made anew
        // only once it has heard one: a new one each time round the loop would miss an answer
        // that comes while another branch is at work (and the first answer after a start comes
        // with the room list's changes it brought), which `sync_retry` waits for. It listens
        // from its first poll on, so from before the start: the first answer can be in before
        // the loop is reached, and the next may take as long as a long poll.
        let mut beat = std::pin::pin!(client.wait_for_sync());
        let _ = crate::wakers::now(beat.as_mut()).await;

        let room_list = match sync.room_list_service().all_rooms().await {
            Ok(list) => list,
            Err(err) => {
                // (The sync was not started yet: there is nothing to stop.)
                unwedge.stop();
                sync_guard.disarm();
                token_saver.shutdown().await;
                return Err(err).sdk_context("could not open the room list");
            }
        };
        let mut entries = room_list_entries(&room_list);

        // What still waited when an earlier session ended comes back as drafts, before the app
        // or the first answer has anything to do with the store.
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let mut waited = None;
        let fenced = || waited::fenced(&self.fenced);
        if self.options.take_waited {
            let taken = Box::pin(waited::take(client, &self.paths, &user_id, &fenced)).await;
            if taken
                .came_back
                .as_ref()
                .is_none_or(|places| !places.is_empty())
            {
                self.emit(MatrixEvent::DraftsCameBack {
                    places: taken.came_back,
                    note: taken.note,
                });
            }
            waited = taken.untold;
        }

        // Before the app opens a room, and before the owner of the send queues begins.
        Box::pin(refused_token::take_marks_off(client, &fenced)).await;

        // Emit `LoggedIn` only after `SyncService::build()` and `all_rooms()` both
        // succeeded so an early setup failure never falsely tells `App` it logged in
        // (`A4-4`).
        emit_session_started(&self.events, user_id.clone(), post_notice);

        // Who announces what is in place before the start: the first answers can bring news,
        // and what nobody hears of is not told again. After `LoggedIn`, though: the app shows
        // no notice while it is logged out.
        let ignore_tracker = safety::IgnoreTracker::start(
            client.clone(),
            self.events.clone(),
            self.options.ignore_grace,
        )
        .await;
        let mut ignored = ignore_tracker.subscribe();
        let notices =
            notify::watch(client, self.events.clone(), ignored.clone(), left.clone()).await;
        let read_here = notify::ReadHere::default();
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let mut own_members = Box::new(notify::OwnMembers::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            read_here.clone(),
            notices.told(),
            door.clone(),
        ));

        // Before the start: with the first sync of a new login they go up.
        let keys_went_up = own_keys::went_up_before(client, &active.crypto).await;
        // Not before what waited is taken back above: it would go out and come back as a draft, too.
        let list = sync.room_list_service();
        let lists = move || outbox::is_up_to_date(&list);
        keeper.begin(client.clone(), people_to_ask, lists);
        start_sync(&sync, &sync_started).await;
        #[cfg(test)]
        rt::sleep(self.options.start_takes).await;
        let mut last_sync_response = crate::time::Instant::now();
        let mut sync_paused = false;

        // What a logout would delete besides this session, for its confirmation.
        let earlier = session::own_earlier_stores(&self.paths, &user_id).await;
        self.emit(MatrixEvent::EarlierStores(earlier));
        let mut searcher = search::Searcher::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
        );
        let mut user_searcher =
            safety::UserSearcher::new(client.clone(), self.events.clone(), ignored.clone());
        let mut dir_searcher =
            directory::DirectorySearcher::new(client.clone(), self.events.clone(), left.clone());
        // Three months of history for search; it starts once the room list is in.
        let mut history = search_history::SearchHistory::new(
            client.clone(),
            self.events.clone(),
            self.options.search_history,
            Some(self.paths.search_dir()),
        );

        // The service may already be running. `get` leaves the state unseen, so the loop
        // still checks it. One that failed at once is the loop's to tell (as offline, if it
        // goes on failing); the bar says connecting until then.
        // (Any subscriber's `get` reads the one state.)
        let state = sync.state().get();
        if !matches!(state, State::Error(_)) {
            self.emit(MatrixEvent::Sync(sync_status(&state, retry.has_answered())));
        }
        // The room list leaves its first state when the first answer of the server
        // has been worked in.
        let mut list_state = list_states(&sync);
        let mut caught_up = false;
        let caught_up_at_start = caught_up_in(&sync.room_list_service().state().get());
        if caught_up_at_start {
            caught_up = true;
            start_check.caught_up(client, left);
            history.caught_up();
            self.emit(MatrixEvent::CaughtUp);
        }
        // As the status line has it: not a stale "needs the key" of the SDK's
        // (`verify::recovery_to_ask`).
        let mut recovery_states = verify::recovery_states(&client.encryption());
        self.emit(MatrixEvent::Recovery(verify::recovery_to_ask(client).await));

        let mut rooms: Vector<RoomListItem> = Vector::new();
        let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
        let own_room_names = people::OwnRoomNames::default();
        let bridges = bridge::BridgeStates::default();
        let (bridge_fetcher, mut bridge_tasks) = bridges.start_supervised_tasks(
            client.clone(),
            left.clone(),
            self.events.clone(),
            own_refresh.clone(),
            bridge_updates,
        );
        // Big uploads a closed or killed page cut off: told once, before an upload of
        // this session's own begins, and before the first rooms (from the loop below): with
        // them the app takes it that all of it was told (`App::tell_interrupted_uploads`).
        let (uploads, more) = big_upload::take_interrupted(client, &self.fenced).await;
        if !uploads.is_empty() || more > 0 {
            self.emit(MatrixEvent::BigUploadsInterrupted { uploads, more });
        }
        let direct_chats = own_lists::DirectChats::default();
        let timelines = rooms::Timelines::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            own_refresh.subscribe(),
            own_room_names.clone(),
            left.clone(),
        )
        .with_direct_chats(direct_chats.clone())
        .with_write_fence(std::sync::Arc::clone(&self.fenced))
        .with_bridges(bridges.clone(), bridge_fetcher.clone())
        .with_late_members(late_members.clone())
        .with_door(door.clone())
        .with_read_here(read_here)
        .with_outbox(keeper.outbox());
        // On the heap: whatever this loop holds itself is on the stack below every command it
        // handles.
        let mut timelines = Box::new(timelines);
        let mut people_mgr = people::People::start(
            client.clone(),
            self.events.clone(),
            own_refresh.clone(),
            own_room_names.clone(),
            left.clone(),
            door.clone(),
        );
        let mut previews = Previews::default();
        // (On the heap, for the size of this loop's future.)
        let mut names = Box::new(names::Names::default());
        let mut verifier = verify::Verifier::start(client, &active.crypto, self.events.clone())
            .with_direct_chats(direct_chats.clone())
            .with_door(door.clone());
        if caught_up_at_start {
            verifier.caught_up();
        }
        // Kept alive for the session: it follows the space hierarchy by itself.
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; SpaceService holds JS handles that are not Send, while natively the Arc is shared between tasks"
            )
        )]
        let space_service =
            std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let (mut space_filters, space_changes) = space_service.subscribe_to_space_filters().await;
        pin_mut!(space_changes);
        let mut spaces_summarizer = SpacesSummarizer::default();
        spaces_summarizer.request(client, &space_filters, left);
        // New rights in a space, or a change of its rooms that leaves the SDK's
        // filters as they were, is not reported by the SDK: the handlers below ask
        // for the spaces to be told again.
        let spaces_poke = std::sync::Arc::new(tokio::sync::Notify::new());

        // One instance for the whole session: it hears of changes to the push rules
        // only while it lives (dropping it removes its listener, and `notify_changes`
        // would close at once).
        let notification_settings = client.notification_settings().await;
        let mut notify_changes = notification_settings.subscribe_to_changes();
        let mut notify_open = true;
        let mut keywords = keywords::Keywords::new(
            client.clone(),
            notification_settings.clone(),
            self.events.clone(),
        );
        let mut pusher = push::Push::new(client.clone(), self.events.clone());
        // Room management asks for the room list to be made again (a room muted here).
        let relist = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut manager = manage::Manager::new(
            client.clone(),
            self.events.clone(),
            own_room_names.clone(),
            people_mgr.sync_poke(),
            own_refresh.clone(),
            left.clone(),
            notification_settings.clone(),
            relist.clone(),
            space_service.clone(),
        )
        .with_crypto(active.crypto.clone())
        .with_bridges(bridges.clone())
        .with_direct_chats(direct_chats)
        .with_door(door.clone());
        let mut devices = devices::Devices::new(client.clone(), self.events.clone());
        let mut identities =
            identity::Identities::new(client.clone(), self.events.clone()).with_door(door.clone());
        devices.offer_recovery_hint(&self.options);
        devices.catch_messages(&active.crypto, &self.options);
        #[cfg(not(target_family = "wasm"))]
        let mut agent = agent::Agent::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            self.options.metadata,
        )
        .with_door(door.clone());
        let mut collector = collect::Collector::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
        );
        let mut emote_mgr = emotes::EmoteManager::new(
            client.clone(),
            self.events.clone(),
            left.clone(),
            space_service.clone(),
            manager.refresh_signal(),
        );
        let emote_handlers = emote_mgr.register_handlers(client);
        let mut calls = calls::Calls::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            caught_up_at_start,
            notification_settings.clone(),
        )
        .with_door(door.clone());
        let rtc_notify_handler = calls.register_handler();
        let call_relist = relist.clone();
        let call_member_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |ev: matrix_sdk::ruma::serde::Raw<matrix_sdk::ruma::events::AnySyncStateEvent>| {
                let relist = call_relist.clone();
                async move {
                    let Ok(Some(ev_type)) = ev.get_field::<String>("type") else {
                        return;
                    };
                    if ev_type == "m.call.member" || ev_type == "org.matrix.msc3401.call.member" {
                        relist.notify_one();
                    }
                }
            },
        ));
        let power_events = self.events.clone();
        let manage_refresh = manager.refresh_signal();
        let power_spaces_poke = spaces_poke.clone();
        let power_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |_ev: matrix_sdk::ruma::events::room::power_levels::SyncRoomPowerLevelsEvent,
                  room: matrix_sdk::Room| {
                let events = power_events.clone();
                let refresh = manage_refresh.clone();
                let spaces_poke = power_spaces_poke.clone();
                async move {
                    manage::emit_room_power(&events, &room).await;
                    manage::bump_refresh(&refresh, room.room_id().as_str());
                    if room.is_space() {
                        spaces_poke.notify_one();
                    }
                }
            },
        ));
        let child_refresh = manager.refresh_signal();
        let child_spaces_poke = spaces_poke.clone();
        // Raw: a room taken out of a space leaves an event with empty content, which
        // the typed event cannot read, and the handler would not be called for it.
        let space_child_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |_ev: matrix_sdk::ruma::serde::Raw<
                matrix_sdk::ruma::events::space::child::SyncSpaceChildEvent,
            >,
                  room: matrix_sdk::Room| {
                let refresh = child_refresh.clone();
                let spaces_poke = child_spaces_poke.clone();
                async move {
                    manage::bump_refresh(&refresh, room.room_id().as_str());
                    spaces_poke.notify_one();
                }
            },
        ));
        // Member events, read from each sync response as a whole (`people::follow_members`
        // says why). Supervised so a panic logs and respawns with bounded backoff (`A4-5`).
        let mut member_follower = {
            let mut initial = Some(room_updates);
            let client = client.clone();
            let user_id = client.user_id().map(ToOwned::to_owned);
            let shared_checks = people_mgr.shared_checks();
            let refresh = manager.refresh_signal();
            let own_refresh = own_refresh.clone();
            let sync_poke = people_mgr.sync_poke();
            crate::reply_guard::SupervisedTask::new("people::follow_members", move |set, _| {
                let updates = initial
                    .take()
                    .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                set.spawn(people::follow_members(
                    updates,
                    user_id.clone(),
                    own_room_names.clone(),
                    shared_checks.clone(),
                    refresh.clone(),
                    own_refresh.clone(),
                    sync_poke.clone(),
                ));
            })
        };
        // Whom the next message in a room is encrypted for (see `late_members`).
        let mut late_follower = {
            let mut initial = Some(late_member_updates);
            let client = client.clone();
            let late_members = late_members.clone();
            crate::reply_guard::SupervisedTask::new("late_members::follow", move |set, _| {
                let updates = initial.take().unwrap_or_else(|| {
                    let updates = client.subscribe_to_all_room_updates();
                    late_members.missed_some(&client);
                    updates
                });
                set.spawn(late_members.clone().follow(client.clone(), updates));
            })
        };
        // Rooms the account is in that a late sync answer makes look invited or knocked:
        // asked about, and handed to this loop to be marked joined again (`still_joined`),
        // which it holds while paused or fenced. Supervised as the member follower is.
        let (mut invitations, follower) = still_joined::hold();
        let mut invitation_check = {
            let mut initial = Some(still_joined_updates);
            let client = client.clone();
            crate::reply_guard::SupervisedTask::new("still_joined::follow", move |set, _| {
                let updates = initial
                    .take()
                    .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                set.spawn(still_joined::follow(
                    client.clone(),
                    updates,
                    follower.clone(),
                ));
            })
        };
        let room_state_handlers = [
            watch_room_state::<matrix_sdk::ruma::events::room::join_rules::SyncRoomJoinRulesEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<
                matrix_sdk::ruma::events::room::history_visibility::SyncRoomHistoryVisibilityEvent,
            >(client, &manager.refresh_signal()),
            watch_room_state::<matrix_sdk::ruma::events::room::encryption::SyncRoomEncryptionEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::avatar::SyncRoomAvatarEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<
                matrix_sdk::ruma::events::room::canonical_alias::SyncRoomCanonicalAliasEvent,
            >(client, &manager.refresh_signal()),
            watch_room_state::<matrix_sdk::ruma::events::room::name::SyncRoomNameEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::topic::SyncRoomTopicEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::retention::SyncRoomRetentionEvent>(
                client,
                &manager.refresh_signal(),
            ),
        ];
        // What a command started and left running here (a recovery, a report): it
        // holds the client, so it ends with the session.
        let mut session_tasks = rt::JoinSet::new();
        if caught_up_at_start {
            session_tasks.spawn(latest::make_up(client.clone()));
            if let Some(untold) = waited.take() {
                let events = self.events.clone();
                session_tasks.spawn(waited::tell(client.clone(), untold, events));
            }
        }
        // Once a session: whether the server has this device's keys, and they are signed
        // ([`own_keys::after_start`]), and in the browser the old logins (`auth::old_logins`).
        let mut looked_at_keys = false;
        // The doctor's measuring of the stores, which a newer request replaces.
        let mut measuring: Option<rt::AbortHandle> = None;
        // When the room list's summary is due.
        let mut rooms_due = RoomsDue::default();
        // Whether the reads for it wait for the room that the app opens with: whatever starts one
        // asks here first.
        let mut first_room = first_room::FirstRoom::default();
        // Commands arriving during a plain freeze (before `ResumeSync` or `Abandon`) are
        // buffered up to this cap so a plain resume does not lose UI work, while `Abandon`
        // discards the entire buffer without writing to shared stores.
        const MAX_PAUSED_COMMANDS: usize = 32;
        let mut paused_commands: std::collections::VecDeque<MatrixCmd> =
            std::collections::VecDeque::new();
        let end = loop {
            if is_browser_panic_abandoned_any() {
                self.put_fence_up();
                paused_commands.clear();
                break SessionEnd::Abandoned;
            }
            // If the write fence was armed synchronously (freeze / trap / abandon),
            // pause sync and hold what is to be sent before polling anything else.
            if self.is_fenced() && !sync_paused {
                sync_paused = true;
                invitations.pause();
                keeper.pause();
                retry.silence.over();
                // A start still on its way would write after the fence.
                sync_ops.end().await;
                stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
            }
            let pending_cmd = if !self.is_fenced() && !sync_paused {
                paused_commands.pop_front()
            } else {
                None
            };
            let incoming_cmd: Option<Option<MatrixCmd>> = if let Some(cmd) = pending_cmd {
                Some(Some(cmd))
            } else {
                let mut recv_cmd: Option<Option<MatrixCmd>> = None;
                // A room's timeline left unused for long goes (see `rooms::IDLE_TIMELINE`).
                let timelines_idle = timelines.idle_due();
                let (retry_at, silence_at) = (retry.next_due(), retry.silence.next_due());
                let stall_at = Some(last_sync_response + self.options.sync_stall);
                let retry_due = rt::until(retry_at);
                let silence_due = rt::until(silence_at);
                let rooms_now = rt::until(rooms_due.at);
                let first_room_looks = rt::until(first_room.next_look());
                let stall_due = rt::until(stall_at);
                // (While the sync fails nobody waits for the second.)
                let silence_at = silence_at.filter(|_| !retry.down());
                let wakes_at = [retry_at, silence_at, stall_at].into_iter().flatten().min();
                keeper.wakes_at(wakes_at.filter(|_| !sync_paused && !self.is_fenced()));
                tokio::select! {
                        () = wait_panic_abandon() => {
                            self.put_fence_up();
                            paused_commands.clear();
                            break SessionEnd::Abandoned;
                        }
                        () = self.fence_notify.notified(), if !sync_paused => {
                            if self.is_fenced() {
                                sync_paused = true;
                                invitations.pause();
                                keeper.pause();
                                retry.silence.over();
                                sync_ops.end().await;
                                stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
                            }
                        }
                    () = first_room_looks, if !sync_paused && !self.is_fenced() => {
                        let now = crate::time::Instant::now();
                        if first_room.is_over(timelines.view(), now)
                            && read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names)
                        {
                            rooms_due.soon(now);
                        }
                    }
                    () = rooms_now => {
                        rooms_due.made();
                        self.emit(MatrixEvent::Rooms(
                            summarize(&rooms, &previews, &names, &ignored, left, &notification_settings, &own_members).await,
                        ));
                    }
                    () = timelines_idle => timelines.drop_idle(crate::time::Instant::now()),
                    Some(diffs) = space_changes.next() => {
                        for diff in diffs {
                            diff.apply(&mut space_filters);
                        }
                        spaces_summarizer.request(client, &space_filters, left);
                        manage::bump_watched(&manager.refresh_signal());
                        emote_mgr.space_changed();
                    }
                    () = spaces_poke.notified() => {
                        spaces_summarizer.request(client, &space_filters, left);
                    }
                    spaces_out = spaces_summarizer.finished() => {
                        if let Some(summary) = spaces_out {
                            self.emit(MatrixEvent::Spaces(summary));
                        }
                        spaces_summarizer.finish_and_reschedule(client, &space_filters, left);
                    }
                    change = notify_changes.recv(), if notify_open => {
                        match change {
                            Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                rooms_due.soon(crate::time::Instant::now());
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                notify_open = false;
                            }
                        }
                    }
                    // A room kept out of the list is one the account is in after all, an
                    // invitation or a knock for one came (making the list showed it), or it
                    // is time to ask the server about one. (A space can be such a room, and
                    // the spaces leave out the rooms that were left: they are told again too.)
                    () = left.due() => {
                        // One that is back has its latest message followed and hydrated from now on.
                        if !first_room.holds() {
                            let _ = read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names);
                        }
                        rooms_due.soon(crate::time::Instant::now());
                        spaces_summarizer.request(client, &space_filters, left);
                    }
                    () = relist.notified() => rooms_due.soon(crate::time::Instant::now()),
                    incoming = verifier.next_incoming() => verifier.on_incoming(incoming).await,
                    // Keys came in from a file: what is on screen may be readable now.
                    () = devices.next_imported() => timelines.retry_decryption().await,
                    Some(diffs) = entries.next() => {
                        for diff in diffs {
                            diff.apply(&mut rooms);
                        }
                        // Batches that came meanwhile are taken in with it: the members and
                        // the previews are seen to once for them all.
                        // Asked with the task's own waker (`wakers::next_now` says why).
                        while let Some(Some(diffs)) =
                            crate::wakers::next_now(std::pin::Pin::new(&mut entries)).await
                        {
                            for diff in diffs {
                                diff.apply(&mut rooms);
                            }
                        }
                        // Emit the first room list right away from in-memory metadata so
                        // startup never blocks on per-room store reads (`OwnMembers` or
                        // `Previews` profile loads).
                        if rooms_due.rooms_came(crate::time::Instant::now()) {
                            rooms_due.made();
                            self.emit(MatrixEvent::Rooms(
                                summarize(&rooms, &previews, &names, &ignored, left, &notification_settings, &own_members).await,
                            ));
                            first_room.listed(crate::time::Instant::now());
                        }
                        if !first_room.holds() && read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names) {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                        notices.arm();
                    }
                    // The timelines stay: the SDK clears every room's event cache in place
                    // when the list changes (each timeline, shown or kept, starts over from
                    // the same empty cache a new one would), and their forwarders, and any
                    // opened later, leave out who is ignored now.
                    Ok(()) = ignored.changed() => {
                        previews.invalidate();
                        if !first_room.holds() {
                            let _ = previews.hydrate(&rooms, left, &ignored);
                        }
                        rooms_due.soon(crate::time::Instant::now());
                    }
                    recount = own_members.finished(), if !first_room.holds() => {
                        let more = own_members.ensure(&rooms, left);
                        // With our membership came everybody's: a room may be called after them.
                        names.look(names::still_there(&rooms, left), true);
                        // Our membership in a room with unread messages came: what came
                        // before it is counted now (see `OwnMembers::compute_late_counts`).
                        if recount || more {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    // Who came in a timeline is in the store now: the SDK's name is older.
                    // (On the heap as the names are.)
                    told = Box::pin(late_members.saved()) => {
                        names.told(told);
                        if !first_room.holds() {
                            names.look(names::still_there(&rooms, left), false);
                        }
                    }
                    named = names.finished() => {
                        names.look(names::still_there(&rooms, left), false);
                        if named {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    done = previews.finished() => {
                        let changed = previews.took(done, &rooms, left);
                        let more = previews.hydrate(&rooms, left, &ignored);
                        if changed || more {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    outcome = token_saver.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Could not save refreshed session tokens; log out and back in if this persists."
                                    .to_owned(),
                            ));
                        }
                    }
                    outcome = bridge_tasks.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Bridge verification stopped unexpectedly.".to_owned(),
                            ));
                        }
                    }
                    outcome = member_follower.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Live member updates stopped unexpectedly.".to_owned(),
                            ));
                        }
                    }
                    // Their end is logged; nothing for the user to do about it.
                    _ = invitation_check.step() => {}
                    _ = late_follower.step() => {}
                    bg = timelines.next_background() => timelines.on_background(bg).await,
                    () = &mut beat => {
                        beat.set(client.wait_for_sync());
                        let now = crate::time::Instant::now();
                        last_sync_response = now;
                        let first = !retry.has_answered();
                        retry.answered(now);
                        let running = matches!(sync.state().get(), State::Running);
                        let came = running && retry.silence.answered(now);
                        if retry.has_answered() {
                            sync_seen.has_answered(running);
                        }
                        if (came || first) && running && !retry.down() {
                            self.emit(MatrixEvent::Sync(SyncStatus::Synced));
                        }
                        if came || (first && retry.has_answered()) {
                            ignore_tracker.sync_is_back();
                        }
                        // The server has this device's own keys by now, or is just getting
                        // them.
                        if !looked_at_keys && !sync_paused && !self.is_fenced() {
                            looked_at_keys = true;
                            session_tasks.spawn(own_keys::after_start(
                                client.clone(),
                                active.crypto.clone(),
                                keys_went_up,
                                std::sync::Arc::clone(&self.fenced),
                                verifier.own_keys(),
                                own_keys::Waits::new(self.options.sign_pauses),
                            ));
                            // The session works, and the clock is right enough for a server's
                            // certificate: old logins kept beside it may go.
                            #[cfg(target_family = "wasm")]
                            session_tasks.spawn(auth::old_logins::drop_old_of_page(
                                active.target.clone(),
                                self.events.clone(),
                            ));
                        }
                    }
                    // Running, and no answer for longer than a long poll takes. The sync is
                    // left alone, as the answer may still come (the next branch takes it for
                    // lost later). While it fails, the bar says what `retry` says.
                    () = silence_due,
                        if !sync_paused && !self.is_fenced() && !retry.down() =>
                    {
                        keeper.timer_comes(silence_at);
                        if retry.silence.noticed(crate::time::Instant::now()) {
                            keeper.outbox().tell(outbox::Input::NoAnswer);
                            tracing::info!("the sync gets no answer");
                            self.emit(MatrixEvent::Sync(SyncStatus::NoAnswer));
                        }
                    }
                    // Running, and no answer for long: the request hangs (a black-holed
                    // network, a hung server, a 429 with a long wait). Counted and told as a
                    // failure (`retry` says when the bar goes offline), and started again at
                    // once: the watchdog's own wait is longer than any of `retry`'s pauses.
                    // Looked at again a stall from now on, whatever the state.
                    // Not while paused or fenced: nothing may start the sync then.
                    () = stall_due => {
                        let now = crate::time::Instant::now();
                        last_sync_response = now;
                        let running = matches!(sync.state().get(), State::Running);
                        if !sync_paused && !self.is_fenced() {
                            keeper.timer_comes(stall_at);
                        }
                        if restarts_stalled(running, sync_paused, self.is_fenced()) {
                            keeper.outbox().tell(outbox::Input::Restarts);
                            let failed = retry.stalled(now);
                            tracing::warn!(in_a_row = failed.in_a_row, "the sync stalled");
                            if failed.went_down {
                                history.offline();
                            }
                            if failed.went_offline {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            let told = SyncTrouble {
                                why: crate::logsafe::TIMED_OUT.to_string(),
                                at: crate::time::Zone::Local.now().strftime("%H:%M").to_string(),
                                in_a_row: failed.in_a_row,
                                reload: failed.reload,
                            };
                            self.emit(MatrixEvent::SyncTrouble(told.clone()));
                            trouble = Some(told);
                            retry.started();
                            sync_ops.enqueue(restart_stalled(sync.clone(), sync_started.clone()));
                        }
                    }
                    // Rooms that look invited but that the server lists as joined: marked so
                    // on the queue of sync operations, as it writes to the store. Not while
                    // paused or fenced: a pause cancels what was queued, and a resume drops
                    // what waits here, as its answer is old (`still_joined::Hold`).
                    Some(rooms) = invitations.due(), if !sync_paused && !self.is_fenced() => {
                        let joins = invitations.join_again(client.clone(), rooms);
                        let (client, late_members) = (client.clone(), late_members.clone());
                        sync_ops.enqueue(async move {
                            joins.await;
                            late_members.tell_where_the_user_is_again(&client);
                        });
                    }
                    () = retry_due, if !sync_paused && !self.is_fenced() => {
                        keeper.timer_comes(retry_at);
                        let due = retry.due(crate::time::Instant::now());
                        if due.start {
                            // A sync that runs is left as it is, and what it answered since
                            // its start still counts.
                            if !matches!(sync.state().get(), State::Running) {
                                retry.started();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out");
                                    }
                                });
                                last_sync_response = crate::time::Instant::now();
                            }
                        }
                        if due.went_offline {
                            self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                        }
                        if due.came_back {
                            tracing::info!("the sync is through again");
                            // The search history catches up on what the outage left
                            // short.
                            history.online();
                            // A failure that came with this timer is the next branch's to
                            // tell (through `retry`), never as "sync error".
                            let state = sync.state().get();
                            if !matches!(state, State::Error(_)) {
                                self.emit(MatrixEvent::Sync(sync_status(
                                    &state,
                                    retry.has_answered(),
                                )));
                            }
                            if let Some(trouble) = trouble.as_mut().filter(|trouble| trouble.reload) {
                                trouble.reload = false;
                                self.emit(MatrixEvent::SyncTrouble(trouble.clone()));
                            }
                        }
                    }
                    Some(state) = sync_state.next() => {
                        if sync_paused || self.is_fenced() {
                            // Expected transition (or 401 after another tab refreshed tokens)
                            // while frozen/fenced: never spin retry timers, emit churn, or
                            // mutate shared `mr.session` with soft/hard logout (`H1`).
                        } else if let State::Error(err) = &state
                            && let Some(soft_logout) = token_rejected(err)
                        {
                            // A token the server no longer takes ends the service with an
                            // error, as every failure does. The session change below says the
                            // same and comes first; this ends the session the same way should
                            // that one be missed, so that it never just stops with "sync error".
                            tracing::warn!(
                                soft_logout,
                                "the server no longer accepts this session"
                            );
                            if soft_logout {
                                break SessionEnd::SoftLogout;
                            }
                            break SessionEnd::Expired;
                        } else if let State::Error(err) = &state {
                            sync_seen.has_ended();
                            let why = sync_why(err);
                            let failed = retry.failed(why, crate::time::Instant::now());
                            tracing::warn!(
                                %why,
                                in_a_row = failed.in_a_row,
                                pause_s = failed.pause.as_secs(),
                                "the sync failed"
                            );
                            if failed.went_down {
                                history.offline();
                            }
                            if failed.went_offline {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            let now = SyncTrouble {
                                why: why.to_string(),
                                at: crate::time::Zone::Local.now().strftime("%H:%M").to_string(),
                                in_a_row: failed.in_a_row,
                                reload: failed.reload,
                            };
                            self.emit(MatrixEvent::SyncTrouble(now.clone()));
                            trouble = Some(now);
                            let clear_cache = failed.repair && event_cache_failed(err);
                            let expire = failed.repair && !clear_cache;
                            let start_now = failed.pause.is_zero();
                            if start_now {
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                            }
                            if clear_cache || expire || start_now {
                                let sync = sync.clone();
                                let client = client.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if clear_cache {
                                        match rt::timeout(
                                            SYNC_REPAIR_TIMEOUT,
                                            paging::clear_caches(client),
                                        )
                                        .await
                                        {
                                            Ok(cleared) => {
                                                tracing::info!(cleared, "starting the event cache anew");
                                            }
                                            Err(_) => {
                                                tracing::warn!("clearing the event cache timed out");
                                            }
                                        }
                                    } else if expire {
                                        tracing::info!("starting the sync sessions anew");
                                        // `expire_sessions` stops the sync first, with a plain
                                        // stop; a start queued before this may have just come.
                                        let expiring = async {
                                            stop_sync(&sync, &started).await;
                                            sync.expire_sessions().await;
                                        };
                                        if rt::timeout(SYNC_REPAIR_TIMEOUT, expiring).await.is_err() {
                                            tracing::warn!("sync.expire_sessions timed out");
                                        }
                                    }
                                    if start_now
                                        && rt::timeout(
                                            SYNC_START_TIMEOUT,
                                            start_sync(&sync, &started),
                                        )
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out");
                                    }
                                });
                            }
                        } else {
                            match state {
                                State::Running => {
                                    retry.observed_running();
                                    retry.silence.waits(crate::time::Instant::now());
                                    sync_seen.runs();
                                }
                                // Unexpected Idle / Terminated (e.g. a timed-out nudge or
                                // pause stop finished late, after a `start()` that was a
                                // no-op): schedule a restart through `retry` so sync never
                                // stays parked (`L1`).
                                State::Idle | State::Terminated => {
                                    sync_seen.has_ended();
                                    retry.silence.over();
                                    retry.schedule_start(
                                        crate::time::Instant::now(),
                                        Duration::from_secs(1),
                                    );
                                }
                                State::Offline | State::Error(_) => {}
                            }
                            if !retry.down() {
                                // While it fails, the bar says what `retry` says: the state says
                                // running on each start.
                                self.emit(MatrixEvent::Sync(sync_status(
                                    &state,
                                    retry.has_answered(),
                                )));
                            }
                        }
                    }
                    Some(state) = list_state.next(), if !caught_up => {
                        if caught_up_in(&state) {
                            caught_up = true;
                            start_check.caught_up(client, left);
                            verifier.caught_up();
                            history.caught_up();
                            calls.set_caught_up();
                            session_tasks.spawn(latest::make_up(client.clone()));
                            self.emit(MatrixEvent::CaughtUp);
                            if let Some(untold) = waited.take() {
                                let events = self.events.clone();
                                session_tasks.spawn(waited::tell(client.clone(), untold, events));
                            }
                        }
                    }
                    report = history.next() => history.on_report(report),
                    Some(_) = recovery_states.next() => {
                        self.emit(MatrixEvent::Recovery(verify::recovery_to_ask(client).await));
                    }
                    change = session_changes.recv(), if session_open => {
                        if let Some(end) = on_session_change(change, &mut session_open)
                            && !sync_paused
                            && !self.is_fenced()
                        {
                            break end;
                        }
                    }
                    command = self.commands.recv() => {
                        recv_cmd = Some(command);
                    }
                }
                recv_cmd
            };
            if let Some(command) = incoming_cmd {
                match command {
                    Some(MatrixCmd::Abandon) => {
                        self.put_fence_up();
                        paused_commands.clear();
                        break SessionEnd::Abandoned;
                    }
                    Some(MatrixCmd::Shutdown) | None => {
                        if self.is_fenced() {
                            paused_commands.clear();
                            break SessionEnd::Abandoned;
                        }
                        break SessionEnd::Shutdown;
                    }
                    Some(MatrixCmd::PauseSync) => {
                        if !sync_paused {
                            sync_paused = true;
                            invitations.pause();
                            keeper.pause();
                            retry.silence.over();
                            // A start still on its way would undo the pause.
                            sync_ops.end().await;
                            stop_for_pause(stop_sync(&sync, &sync_started), "pause").await;
                        }
                    }
                    Some(MatrixCmd::ResumeSync) => {
                        if !self.is_fenced() {
                            let was_paused = std::mem::replace(&mut sync_paused, false);
                            if was_paused {
                                invitations.resume();
                            }
                            let current = sync.state().get();
                            // Off the loop like a nudge (`A4-8`): a stalled start must not
                            // hold up `Shutdown` or the commands buffered while paused. A
                            // fence that comes meanwhile cancels it before it stops the sync.
                            let runs = matches!(current, State::Running);
                            let start = was_paused || retry.nudged() || !runs;
                            if start {
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                            }
                            if was_paused {
                                keeper.resume();
                            } else if !runs {
                                // (Not `Restarts`: a start from before this may have begun, and
                                // then the one below does not.)
                                keeper.outbox().tell(outbox::Input::NetworkGone);
                            }
                            // Who comes back expects what failed to be tried now. (As for a nudge,
                            // told last.)
                            keeper.outbox().try_all();
                            if start {
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out on resume");
                                    }
                                });
                            }
                        }
                    }
                    // While fenced or paused during a freeze, buffer commands (bounded) so a
                    // plain resume delivers them in order while `Abandon` drops them untouched.
                    // Once the cap is reached, keep the first 32 commands in order and refuse
                    // the excess command instead of dropping an earlier one silently.
                    Some(command) if self.is_fenced() || sync_paused => {
                        if paused_commands.len() >= MAX_PAUSED_COMMANDS {
                            tracing::warn!("paused worker command buffer full: refusing command");
                            // A message or files go back to their conversation, as not
                            // sent; what the app says of big uploads waiting or gone it
                            // says again in full on resume (`App::resume_sync`), nothing
                            // the user did; anything else is refused with a word.
                            if !refuse_send(&self.events, &command, PAUSED_FULL)
                                && !matches!(
                                    command,
                                    MatrixCmd::BigUpload(
                                        BigUploadCmd::Waiting { .. }
                                            | BigUploadCmd::Forget { .. }
                                            | BigUploadCmd::Cancel { .. }
                                            | BigUploadCmd::Told
                                            | BigUploadCmd::Keep { .. }
                                    )
                                )
                            {
                                self.emit(MatrixEvent::ActionFailed(
                                    "The Matrix side is paused; try again once this tab resumes."
                                        .to_owned(),
                                ));
                            }
                            drop(command);
                        } else {
                            paused_commands.push_back(command);
                        }
                    }
                    Some(MatrixCmd::Recover { key }) => {
                        // Can take a while (downloads keys); must not block the loop.
                        let client = client.clone();
                        let events = self.events.clone();
                        let key = RecoveryKey::typed(&key);
                        let then = devices.after_recovery(key.clone());
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(async move {
                            let recovered = run_guarded_recover(events.clone(), async move {
                                recovery::unlock(&client, &key).await
                            })
                            .await;
                            if recovered {
                                run_guarded_fetching(events, then).await;
                            }
                        });
                    }
                    Some(MatrixCmd::Logout) => {
                        // While the session can still say so: this device's pusher goes
                        // (bounded to `LOGOUT_TIME`). What ends or freezes the session is
                        // heard meanwhile, as in the loop around this; every other command
                        // goes with the session. On the heap: this loop's future is large.
                        sync_ops.cancel();
                        let logging_out = Box::pin(async {
                            let logout_push = pusher.before_logout();
                            tokio::pin!(logout_push);
                            let mut pusher_gone = false;
                            loop {
                                if is_browser_panic_abandoned_any() {
                                    self.put_fence_up();
                                    break SessionEnd::Abandoned;
                                }
                                if self.is_fenced() && !sync_paused {
                                    sync_paused = true;
                                    invitations.pause();
                                    keeper.pause();
                                    retry.silence.over();
                                    sync_ops.end().await;
                                    stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
                                }
                                // While the page is frozen nobody knows whose session it is.
                                if pusher_gone && !self.is_fenced() {
                                    break SessionEnd::LoggedOut;
                                }
                                tokio::select! {
                                    () = &mut logout_push, if !pusher_gone => pusher_gone = true,
                                    () = wait_panic_abandon() => {}
                                    () = self.fence_notify.notified(), if !sync_paused => {}
                                    next = self.commands.recv() => match next {
                                        Some(MatrixCmd::Abandon) => {
                                            self.put_fence_up();
                                            break SessionEnd::Abandoned;
                                        }
                                        Some(MatrixCmd::Shutdown) | None => {
                                            break if self.is_fenced() {
                                                SessionEnd::Abandoned
                                            } else {
                                                SessionEnd::Shutdown
                                            };
                                        }
                                        Some(_) => {}
                                    },
                                }
                            }
                        });
                        break logging_out.await;
                    }
                    Some(command @ (MatrixCmd::NudgeSync | MatrixCmd::NudgeSyncAfterFocus)) => {
                        let stale = if matches!(command, MatrixCmd::NudgeSync) {
                            SYNC_NUDGE_STALE
                        } else {
                            SYNC_FOCUS_STALE
                        };
                        // Browser refocus / nudge: flush any held timeline snapshot at
                        // once instead of waiting on a clamped background timer.
                        timelines.flush_open_timeline();
                        if !sync_paused {
                            let current = sync.state().get();
                            let network_back = retry.network_back();
                            // A start that waits for its pause comes now; what failed
                            // before still counts (see `Retry::nudged`). Run off the session
                            // loop in a single-slot cancellable task with per-step timeouts so
                            // a stalled `sync.stop()`/`start()` never blocks `Shutdown` or
                            // user commands (`A4-8`).
                            let runs = matches!(current, State::Running);
                            if retry.nudged() || !runs {
                                if !runs {
                                    // (Not `Restarts`, as in `ResumeSync`.)
                                    keeper.outbox().tell(outbox::Input::NetworkGone);
                                }
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out during nudge");
                                    }
                                });
                            } else if network_back
                                || should_restart_running_sync(last_sync_response.elapsed(), stale)
                            {
                                keeper.outbox().tell(outbox::Input::Restarts);
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    let wait_idle = wait_sync_not_running(&sync);
                                    run_nudge_restart(
                                        stop_sync(&sync, &started),
                                        wait_idle,
                                        start_sync(&sync, &started),
                                        SYNC_STOP_TIMEOUT,
                                        SYNC_START_TIMEOUT,
                                    )
                                    .await;
                                });
                            }
                            // Who comes back expects what failed to be tried now. (Told last: it is not
                            // to go before what is said above is known.)
                            keeper.outbox().try_all();
                        }
                    }
                    // The network goes before the requests on their way fail, and in the
                    // browser one of them can hang for long. Nothing while paused: the
                    // resume starts the sync, and that fails at once without a network.
                    Some(MatrixCmd::NetworkGone) => {
                        if !sync_paused && !self.is_fenced() {
                            keeper.outbox().tell(outbox::Input::NetworkGone);
                            let went_down = !retry.down();
                            if retry.network_gone(crate::time::Instant::now()) {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            if went_down {
                                history.offline();
                            }
                        }
                    }
                    Some(MatrixCmd::Previews(wanted)) => {
                        // (Turned on while the list still waits: it is seen to with the rest.)
                        if previews.set_enabled(wanted) && !(wanted && first_room.holds()) {
                            previews.listen(client, &rooms, left);
                            let _ = previews.hydrate(&rooms, left, &ignored);
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    Some(MatrixCmd::Verification(command)) => verifier.handle(command).await,
                    Some(MatrixCmd::Manage(command)) => {
                        if let manage::ManageCmd::Info { room_id } = &command {
                            bridge_fetcher.request(room_id);
                        }
                        manager.handle(command);
                    }
                    Some(MatrixCmd::Devices(command)) => devices.handle(command),
                    Some(MatrixCmd::Keywords(command)) => keywords.handle(command),
                    Some(MatrixCmd::Push(command)) => pusher.handle(command),
                    Some(MatrixCmd::Identity(command)) => identities.handle(command),
                    #[cfg(not(target_family = "wasm"))]
                    Some(MatrixCmd::Agent(command)) => agent.handle(command),
                    Some(MatrixCmd::Collect(command)) => collector.handle(command),
                    Some(MatrixCmd::SearchMessages { generation, query }) => {
                        searcher.start(generation, query);
                    }
                    Some(MatrixCmd::WaitedTold) => waited::told(client, &self.fenced).await,
                    Some(MatrixCmd::AskQueued { request }) => {
                        let (client, events) = (client.clone(), self.events.clone());
                        let listed = timelines.listed_drafts();
                        // (Asked before the send queue is: what goes over from one to the other
                        // meanwhile is found in both, not in none.)
                        let before = timelines.alone_waits();
                        // (It comes each second while the question stands.)
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(async move {
                            let look = Queued::of_session(&client, &listed);
                            let (queued, drafts) = look.await;
                            let _ = events.send(MatrixEvent::Queued {
                                request: Some(request),
                                queued: queued.or_before(before),
                                drafts,
                            });
                        });
                    }
                    Some(MatrixCmd::CancelSearch) => searcher.cancel(),
                    Some(MatrixCmd::SearchHistory { enabled }) => {
                        // Kept for the next session too.
                        self.options.search_history = enabled;
                        history.set_enabled(enabled);
                    }
                    Some(MatrixCmd::IgnoreUser { request, user_id }) => {
                        ignore_tracker.set(request, user_id, true);
                    }
                    Some(MatrixCmd::UnignoreUser { request, user_id }) => {
                        ignore_tracker.set(request, user_id, false);
                    }
                    Some(MatrixCmd::ReportContent {
                        room_id,
                        event_id,
                        reason,
                    }) => {
                        let client = client.clone();
                        let events = self.events.clone();
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(run_guarded_report_content(
                            events.clone(),
                            async move {
                                safety::report_content(client, events, room_id, event_id, reason)
                                    .await;
                            },
                        ));
                    }
                    Some(MatrixCmd::SearchUsers { generation, query }) => {
                        user_searcher.start(generation, query);
                    }
                    Some(MatrixCmd::CancelUserSearch) => user_searcher.cancel(),
                    Some(MatrixCmd::FetchUserProfile {
                        request,
                        user_id,
                        room_id,
                    }) => people_mgr.fetch_user_profile(request, user_id, room_id),
                    Some(MatrixCmd::SetOwnDisplayName { name }) => {
                        people_mgr.set_display_name(name);
                    }
                    Some(MatrixCmd::SetOwnAvatar { source, metadata }) => {
                        people_mgr.set_avatar(source, metadata);
                    }
                    Some(MatrixCmd::RemoveOwnAvatar) => {
                        people_mgr.remove_avatar();
                    }
                    Some(MatrixCmd::SearchDirectory {
                        generation,
                        query,
                        server,
                    }) => dir_searcher.start(generation, query, server),
                    Some(MatrixCmd::DirectoryNextPage { generation }) => {
                        dir_searcher.next_page(generation);
                    }
                    Some(MatrixCmd::CancelDirectorySearch) => dir_searcher.cancel(),
                    Some(MatrixCmd::EnsureEmotePacks { room_id }) => emote_mgr.ensure(room_id),
                    Some(MatrixCmd::SetImagePackEnabledGlobally {
                        room_id,
                        state_key,
                        enabled,
                    }) => emote_mgr.set_enabled_globally(room_id, state_key, enabled),
                    Some(MatrixCmd::MeasureStores { generation }) => {
                        if let Some(old) = measuring.take() {
                            old.abort();
                        }
                        let client = client.clone();
                        let events = self.events.clone();
                        while session_tasks.try_join_next().is_some() {}
                        measuring = Some(session_tasks.spawn(async move {
                            measure_stores(client, events, generation).await;
                        }));
                    }
                    Some(MatrixCmd::DeclineCall { room_id, event_id }) => {
                        calls.decline_call(room_id, event_id);
                    }
                    Some(MatrixCmd::OpenCallLink { room_id }) => {
                        calls.open_call_link(room_id);
                    }
                    Some(command) => match command.home() {
                        Home::Timelines => timelines.handle_in_session(command).await,
                        // For a login that has ended.
                        Home::Login => drop(command),
                        Home::Session => command.has_no_arm(),
                    },
                }
            }
        };
        if !matches!(end, SessionEnd::Shutdown) {
            // Nothing goes out any more, through the queues or past them.
            Box::pin(keeper.end()).await;
        }
        sync_ops.end().await;
        spaces_summarizer.cancel();
        // On `Abandoned` (lost `mr.worker` on freeze takeover, JS trap, or panic), stop the
        // token saver and active sync FIRST before tearing down local state (the send queues are
        // off already).
        if matches!(end, SessionEnd::Abandoned) {
            token_saver.shutdown().await;
            let _ = rt::timeout(Duration::from_secs(2), stop_sync(&sync, &sync_started)).await;
        }
        drop(power_handler);
        drop(space_child_handler);
        drop(rtc_notify_handler);
        drop(call_member_handler);
        member_follower.abort_all();
        invitation_check.abort_all();
        late_follower.abort_all();
        bridge_tasks.abort_all();
        drop(emote_handlers);
        drop(room_state_handlers);
        if matches!(end, SessionEnd::Abandoned) {
            verifier.abandon().await;
        } else {
            verifier.stop().await;
        }
        unwedge.stop();
        people_mgr.stop();
        manager.stop();
        devices.stop();
        keywords.stop();
        pusher.stop();
        identities.stop();
        #[cfg(not(target_family = "wasm"))]
        agent.stop();
        collector.stop();
        calls.stop();
        emote_mgr.stop();
        searcher.cancel();
        history.stop().await;
        user_searcher.stop();
        dir_searcher.stop();
        ignore_tracker.stop();
        session_tasks.abort_all();
        drop(measuring);
        left.stop();
        if matches!(end, SessionEnd::Shutdown) {
            // Give files sent right before quitting a moment to reach the send queue's
            // persistent store before tearing timelines down.
            timelines.finish_uploads(upload::SHUTDOWN_WAIT).await;
            // (Until here, for what was written or forwarded right before quitting.)
            Box::pin(keeper.end()).await;
        }
        // (Nothing is stored any more: this loop did it.)
        self.ended.firsts = timelines.first_drafts();
        timelines.stop().await;
        // Do not hang on exit if the server is unreachable (already stopped above on Abandoned).
        if !matches!(end, SessionEnd::Abandoned) {
            let _ = rt::timeout(Duration::from_secs(2), stop_sync(&sync, &sync_started)).await;
        }
        sync_guard.disarm();
        // It begins no save after this. One whose file is being written goes on: what is
        // next done with the session file waits for it ([`TokenWrites`]).
        token_saver.shutdown().await;
        // Once more on the way out, in case a refresh happened during the shutdown
        // (never on `Abandoned` or while fenced).
        let saving = TokenSave {
            paths: self.paths.clone(),
            client: client.clone(),
            passphrase: zeroize::Zeroizing::new(passphrase.to_owned()),
            in_keyring,
            keyring_profile: keyring_profile.map(str::to_owned),
            writes: token_writes.clone(),
        };
        if matches!(end, SessionEnd::Shutdown)
            && !self.is_fenced()
            && let Err(err) = saving.save().await
            // Refused for a fence that came up meanwhile: nothing failed.
            && !self.is_fenced()
        {
            tracing::error!(why = %crate::logsafe::kind_any(&err), "could not save the session");
        }
        Ok(end)
    }
}

/// Panic-guarded wrapper for `MatrixCmd::Recover`: whether the key was accepted.
async fn run_guarded_recover(
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<Recovered, String>>,
) -> bool {
    let events_fail = events.clone();
    let recovered = std::sync::atomic::AtomicBool::new(false);
    crate::reply_guard::run_or_reply_on_panic(
        "session::recover",
        async {
            let result = work.await;
            recovered.store(result.is_ok(), std::sync::atomic::Ordering::Relaxed);
            let _ = events.send(MatrixEvent::RecoverResult(result));
        },
        move || {
            let _ = events_fail.send(MatrixEvent::RecoverResult(Err(
                "Recovery failed unexpectedly.".to_owned(),
            )));
        },
    )
    .await;
    recovered.into_inner()
}

/// Panic-guarded wrapper for what follows `MatrixCmd::Recover`: fetching what was caught
/// while the account was logged out.
async fn run_guarded_fetching(
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()>,
) {
    crate::reply_guard::run_or_reply_on_panic("session::fetch_caught", work, move || {
        let _ = events.send(MatrixEvent::Devices(DevicesEvent::Fetching(
            Fetching::Failed(Some("something went wrong on this device")),
        )));
    })
    .await;
}

/// Panic-guarded wrapper for `MatrixCmd::ReportContent`.
async fn run_guarded_report_content(
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()>,
) {
    crate::reply_guard::run_or_reply_on_panic("session::report_content", work, move || {
        let _ = events.send(MatrixEvent::ReportResult(Err(
            "Reporting the message failed unexpectedly.".to_owned(),
        )));
    })
    .await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorRetryAction {
    Retry,
    Shutdown,
    /// The browser's page gave the worker up (a panic, a trap, a takeover): nothing more
    /// is written.
    Abandon,
    Logout,
}

/// Answers a command that reached the worker during A4-4 session-error backoff or the
/// `Client` drop fence so no user-intent command or in-flight request is dropped silently.
/// Idempotent/background commands that `LoggedIn` re-issues anyway
/// are skipped quietly without spamming toasts.
fn refuse_command_during_restart(command: MatrixCmd, events: &crate::matrix::MatrixEventTx) {
    match command {
        MatrixCmd::InThread { command, .. } => refuse_command_during_restart(*command, events),
        MatrixCmd::SendFiles { send, .. } => {
            let _ = events.send(MatrixEvent::FilesNotSent {
                send,
                reason: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::BigUpload(BigUploadCmd::Start {
            upload, attempt, ..
        }) => {
            let _ = events.send(MatrixEvent::BigUpload(BigUploadUpdate {
                upload,
                attempt,
                state: BigUploadState::Failed(RESTARTING.to_owned()),
            }));
        }
        MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }) => {
            let _ = events.send(MatrixEvent::BigUpload(BigUploadUpdate {
                upload,
                attempt: 0,
                state: BigUploadState::Cancelled { sent: false },
            }));
        }
        // What the app notes of big uploads and the files waiting behind them is let go:
        // a restart comes only before a login, and only the browser has big uploads.
        // The page says its notes again in full when it resumes
        // (`App::renote_big_uploads`), and a start begins with none; until then a
        // refused Cancel or SendFiles leaves the worker's notes as they were.
        MatrixCmd::BigUpload(
            BigUploadCmd::Waiting { .. }
            | BigUploadCmd::Forget { .. }
            | BigUploadCmd::Told
            | BigUploadCmd::Keep { .. },
        ) => {}
        // The whole message came back when the worker before went.
        MatrixCmd::TakeFileOut { .. } => {}
        MatrixCmd::SaveFile { file, open, .. } => {
            let _ = events.send(MatrixEvent::FileSaved {
                key: file.key,
                open,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::Recover { .. } => {
            let _ = events.send(MatrixEvent::RecoverResult(Err(
                RESTARTING.to_owned()
            )));
        }
        MatrixCmd::RetryDecryption { room_id, event_id } => {
            let _ = events.send(MatrixEvent::DecryptionRetried {
                room_id,
                event_id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::EventByTimestamp {
            request, room_id, ..
        } => {
            let _ = events.send(MatrixEvent::DateEvent {
                request,
                room_id,
                result: Err(DateJumpError::Failed),
            });
        }
        MatrixCmd::FetchSource { request, .. } => {
            let _ = events.send(MatrixEvent::Source {
                request,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchEditHistory { request, .. } => {
            let _ = events.send(MatrixEvent::EditHistory {
                request,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchUserProfile { request, .. } => {
            let _ = events.send(MatrixEvent::UserProfile {
                request,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::ListThreads {
            room_id,
            generation,
            ..
        } => {
            let _ = events.send(MatrixEvent::ThreadsFailed {
                room_id,
                generation,
            });
        }
        MatrixCmd::Paginate { generation, .. } => {
            let _ = events.send(MatrixEvent::PaginateFailed {
                generation,
                newer: false,
            });
        }
        // A failed page of newer messages, as any other: not the end of the slice.
        MatrixCmd::PaginateForwards { generation, .. } => {
            let _ = events.send(MatrixEvent::PaginateFailed {
                generation,
                newer: true,
            });
        }
        MatrixCmd::OpenEvent { generation, .. } => {
            let _ = events.send(MatrixEvent::JumpFailed {
                generation,
                reason: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::SearchMessages { generation, .. } => {
            let _ = events.send(MatrixEvent::SearchResults {
                generation,
                hits: Vec::new(),
                done: true,
                note: Some(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::SearchUsers { generation, .. } => {
            let _ = events.send(MatrixEvent::UserSearchResults {
                generation,
                results: Vec::new(),
                more: false,
            });
        }
        MatrixCmd::SearchDirectory { generation, .. }
        | MatrixCmd::DirectoryNextPage { generation } => {
            let _ = events.send(MatrixEvent::DirectoryError {
                generation,
                message: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::MeasureStores { generation } => {
            let _ = events.send(MatrixEvent::DoctorStoreSizes {
                generation,
                sizes: None,
            });
            let _ = events.send(MatrixEvent::DoctorMediaMetrics {
                generation,
                metrics: None,
            });
        }
        MatrixCmd::SetImagePackEnabledGlobally {
            room_id,
            state_key,
            enabled,
        } => {
            let _ = events.send(MatrixEvent::ImagePackGlobalResult {
                room_id,
                state_key,
                enabled,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::SetOwnDisplayName { .. } => {
            let _ = events.send(MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::DisplayName,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::SetOwnAvatar { .. } => {
            let _ = events.send(MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::Avatar,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::RemoveOwnAvatar => {
            let _ = events.send(MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::RemoveAvatar,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::ReportContent { .. } => {
            let _ = events.send(MatrixEvent::ReportResult(Err(
                RESTARTING.to_owned()
            )));
        }
        MatrixCmd::IgnoreUser { request, user_id } => {
            let _ = events.send(MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored: true,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::UnignoreUser { request, user_id } => {
            let _ = events.send(MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored: false,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::Forward { to_room_id, .. } => {
            let _ = events.send(MatrixEvent::ForwardResult {
                to_room_id,
                to_room_name: String::new(),
                result: Err("Could not forward that message: the connection restarts".to_owned()),
            });
        }
        MatrixCmd::EndPoll { .. } => {
            let why = "Could not end poll: the connection restarts";
            let _ = events.send(MatrixEvent::ActionFailed(why.to_owned()));
        }
        MatrixCmd::DeclineCall { room_id, event_id } => {
            let _ = events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::OpenCallLink { room_id } => {
            let _ = events.send(MatrixEvent::CallLink {
                room_id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchPinned { room_id } => {
            let _ = events.send(MatrixEvent::PinnedList {
                room_id,
                items: Vec::new(),
                error: Some(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchAudio { id, .. } => {
            let _ = events.send(MatrixEvent::AudioFetched {
                id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchVideo { id, .. } => {
            let _ = events.send(MatrixEvent::VideoFetched {
                id,
                result: Err(crate::video::FetchError::Failed),
            });
        }
        MatrixCmd::FetchSpeech { id, .. } => {
            let _ = events.send(MatrixEvent::SpeechFetched {
                id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        #[cfg(not(target_family = "wasm"))]
        MatrixCmd::Agent(agent_cmd) => match agent_cmd {
            AgentCmd::Send { request, .. }
            | AgentCmd::Reply { request, .. }
            | AgentCmd::Edit { request, .. }
            | AgentCmd::Upload { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Sent {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Read { request, .. } | AgentCmd::Page { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Read {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Watch { room_id } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::WatchEnded {
                    room_id,
                    reason: "reconnecting to the server".to_owned(),
                }));
            }
            AgentCmd::React { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Reacted {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Find { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Found {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Fetch { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Fetched {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Unwatch { .. } | AgentCmd::GiveUp { .. } => {}
        },
        // A message goes back to its conversation (`App::draft_not_sent`).
        MatrixCmd::Send { send, .. } => {
            let _ = events.send(MatrixEvent::TextNotSent {
                send,
                reason: RESTARTING.to_owned(),
            });
        }
        // And a change to its message (`App::on_edit_not_sent`).
        MatrixCmd::Edit { send, .. } => {
            let _ = events.send(MatrixEvent::EditNotSent {
                send,
                reason: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::Collect(cmd) => match cmd {
            CollectCmd::Archive { request, .. } => {
                let _ = events.send(MatrixEvent::Collect(CollectEvent::Archived {
                    request,
                    result: Err(RESTARTING.to_owned()),
                }));
            }
            CollectCmd::Unread { request, .. } | CollectCmd::Last { request, .. } => {
                let _ = events.send(MatrixEvent::Collect(CollectEvent::Unread {
                    request,
                    result: Err(RESTARTING.to_owned()),
                }));
            }
            CollectCmd::Gallery { request, from, .. } => {
                let _ = events.send(MatrixEvent::Collect(CollectEvent::GalleryDone {
                    request,
                    end: GalleryEnd {
                        cut: Some(crate::collect::Cut::LoadFailed),
                        from,
                    },
                    memory: None,
                }));
            }
            CollectCmd::Cancel => {}
        },
        MatrixCmd::Redact { .. }
        | MatrixCmd::ToggleReaction { .. }
        | MatrixCmd::Retry { .. }
        | MatrixCmd::Discard { .. }
        | MatrixCmd::Pin { .. }
        | MatrixCmd::SendSticker { .. }
        | MatrixCmd::SendPoll { .. }
        | MatrixCmd::EditPoll { .. }
        | MatrixCmd::VotePoll { .. }
        | MatrixCmd::Join { .. }
        | MatrixCmd::MarkRead { .. }
        | MatrixCmd::SetUnread { .. }
        | MatrixCmd::MarkRoomsRead { .. }
        | MatrixCmd::Devices(_)
        | MatrixCmd::Manage(_)
        | MatrixCmd::Verification(_)
        | MatrixCmd::Keywords(_)
        | MatrixCmd::Identity(_)
        | MatrixCmd::Push(_)
        | MatrixCmd::Saved(_) => {
            let _ = events.send(MatrixEvent::ActionFailed(RESTARTING.to_owned()));
        }
        // Idempotent / background / lifecycle commands re-issued automatically on `LoggedIn`
        // (or already handled by callers).
        MatrixCmd::LoginPassword { .. }
        | MatrixCmd::LoginBrowser { .. }
        | MatrixCmd::LoginQr { .. }
        | MatrixCmd::LoginQrDigits { .. }
        | MatrixCmd::ReauthPassword { .. }
        | MatrixCmd::ReauthBrowser
        | MatrixCmd::CancelLogin
        | MatrixCmd::RetryRestore
        | MatrixCmd::Logout
        | MatrixCmd::Shutdown
        | MatrixCmd::SearchHistory { .. }
        | MatrixCmd::OpenRoom { .. }
        | MatrixCmd::OpenThread { .. }
        | MatrixCmd::CloseRoom
        | MatrixCmd::CancelOpenEvent { .. }
        | MatrixCmd::Typing { .. }
        | MatrixCmd::Previews(_)
        | MatrixCmd::NudgeSync
        | MatrixCmd::NudgeSyncAfterFocus
        | MatrixCmd::NetworkGone
        | MatrixCmd::FetchImage { .. }
        | MatrixCmd::FetchAvatar { .. }
        | MatrixCmd::FetchEmotePicture { .. }
        | MatrixCmd::FetchAnimation { .. }
        | MatrixCmd::FetchBrowserAnim { .. }
        | MatrixCmd::LinkPreview { .. }
        | MatrixCmd::EnsureEmotePacks { .. }
        | MatrixCmd::FetchMembers { .. }
        | MatrixCmd::SaveDraft { .. }
        | MatrixCmd::KeepDrafts { .. }
        | MatrixCmd::ForgetDrafts { .. }
        | MatrixCmd::CancelSearch
        | MatrixCmd::WaitedTold
        | MatrixCmd::AskQueued { .. }
        | MatrixCmd::CancelUserSearch
        | MatrixCmd::CancelDirectorySearch
        | MatrixCmd::CancelAudio
        | MatrixCmd::CancelVideo
        | MatrixCmd::CancelSpeech { .. }
        // The browser's freeze and its end: no session runs to pause, and the write fence
        // the page arms holds for the next one (`Worker::is_fenced`).
        | MatrixCmd::PauseSync
        | MatrixCmd::ResumeSync
        | MatrixCmd::Abandon => {}
    }
}

/// Waits `delay` before retrying a failed session while still honoring `Shutdown`,
/// `Logout`, and `SearchHistory` updates immediately and refusing any other queued
/// user-intent command visibly instead of dropping it silently.
async fn wait_session_error_retry(
    commands: &mut UnboundedReceiver<MatrixCmd>,
    search_history: &mut bool,
    events: &crate::matrix::MatrixEventTx,
    delay: Duration,
) -> ErrorRetryAction {
    let retry = rt::sleep(delay);
    tokio::pin!(retry);
    loop {
        tokio::select! {
            biased;
            () = wait_panic_abandon() => return ErrorRetryAction::Abandon,
            _ = &mut retry => return ErrorRetryAction::Retry,
            command = commands.recv() => match command {
                Some(MatrixCmd::Abandon) => return ErrorRetryAction::Abandon,
                Some(MatrixCmd::Shutdown) | None => return ErrorRetryAction::Shutdown,
                Some(MatrixCmd::Logout) => return ErrorRetryAction::Logout,
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    *search_history = enabled;
                }
                Some(other) => refuse_command_during_restart(other, events),
            },
        }
    }
}

/// Waits up to `timeout` until `is_alive` says no strong `Client` is left: whether none
/// is. For a logout during the drop fence, which takes no more commands.
async fn wait_weak_client_dropped(is_alive: impl Fn() -> bool, timeout: Duration) -> bool {
    let deadline = crate::time::Instant::now() + timeout;
    loop {
        if !is_alive() {
            return true;
        }
        let now = crate::time::Instant::now();
        if now >= deadline {
            return false;
        }
        rt::sleep(Duration::from_millis(25).min(deadline.saturating_duration_since(now))).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FenceOutcome {
    Dropped,
    TimedOut,
    Shutdown,
    Logout,
}

/// Waits up to `timeout` for the previous `Client` (`is_alive`) to drop while continuing
/// to honor `Shutdown`, `Logout`, and `SearchHistory` immediately and refusing queued
/// user-intent commands cleanly.
async fn wait_client_drop_fence(
    is_alive: impl Fn() -> bool,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    search_history: &mut bool,
    events: &crate::matrix::MatrixEventTx,
    timeout: Duration,
) -> FenceOutcome {
    let deadline = crate::time::Instant::now() + timeout;
    loop {
        if !is_alive() {
            return FenceOutcome::Dropped;
        }
        let now = crate::time::Instant::now();
        if now >= deadline {
            return FenceOutcome::TimedOut;
        }
        let step = Duration::from_millis(25).min(deadline.saturating_duration_since(now));
        tokio::select! {
            biased;
            // The browser's page gave the worker up: it stops, writing nothing, as at a
            // shutdown here.
            () = wait_panic_abandon() => return FenceOutcome::Shutdown,
            _ = rt::sleep(step) => {}
            command = commands.recv() => match command {
                Some(MatrixCmd::Shutdown | MatrixCmd::Abandon) | None => {
                    return FenceOutcome::Shutdown;
                }
                Some(MatrixCmd::Logout) => return FenceOutcome::Logout,
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    *search_history = enabled;
                }
                Some(other) => refuse_command_during_restart(other, events),
            },
        }
    }
}

/// Emits `LoggedIn` (plus any post-login notice and initial `Connecting` status) only
/// after `SyncService::build()` and `all_rooms()` both succeeded (`A4-4`).
fn emit_session_started(
    events: &crate::matrix::MatrixEventTx,
    user_id: String,
    post_notice: Option<String>,
) {
    let _ = events.send(MatrixEvent::LoggedIn { user_id });
    if let Some(notice) = post_notice {
        let _ = events.send(MatrixEvent::ActionFailed(notice));
    }
    let _ = events.send(MatrixEvent::Sync(SyncStatus::Connecting));
}

/// Ensures `SyncService::stop()` still runs if `run_session` exits early (`?`) or unwinds
/// on panic, so the SDK's background sliding-sync and encryption-sync tasks drop their
/// strong `Client` clones instead of remaining alive over SingleProcess SQLite stores.
struct SyncStopGuard {
    sync: Option<std::sync::Arc<SyncService>>,
    started: SyncStarted,
}

impl SyncStopGuard {
    fn new(sync: std::sync::Arc<SyncService>, started: SyncStarted) -> Self {
        Self {
            sync: Some(sync),
            started,
        }
    }

    fn disarm(&mut self) {
        self.sync = None;
    }
}

impl Drop for SyncStopGuard {
    fn drop(&mut self) {
        let Some(sync) = self.sync.take() else {
            return;
        };
        let started = self.started.clone();
        #[cfg(not(target_family = "wasm"))]
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = rt::timeout(SYNC_STOP_TIMEOUT, stop_sync(&sync, &started)).await;
            });
        }
        #[cfg(target_family = "wasm")]
        rt::spawn(async move {
            let _ = rt::timeout(SYNC_STOP_TIMEOUT, stop_sync(&sync, &started)).await;
        });
    }
}

/// Single-slot coalescing off-loop runner for `spaces::summarize` so SQLite reads for
/// space children/power levels never block `run_session`'s `select!` loop.
#[derive(Default)]
struct SpacesSummarizer {
    task: Option<rt::JoinHandle<Vec<SpaceSummary>>>,
    dirty: bool,
}

impl SpacesSummarizer {
    fn request(
        &mut self,
        client: &Client,
        filters: &Vector<matrix_sdk_ui::spaces::SpaceFilter>,
        left: &left::LeftRooms,
    ) {
        if self.task.is_some() {
            self.dirty = true;
            return;
        }
        self.spawn(client, filters, left);
    }

    fn spawn(
        &mut self,
        client: &Client,
        filters: &Vector<matrix_sdk_ui::spaces::SpaceFilter>,
        left: &left::LeftRooms,
    ) {
        let client = client.clone();
        let filters = filters.clone();
        let left = left.clone();
        self.dirty = false;
        self.task = Some(rt::spawn(async move {
            match crate::crash::catch_unwind_future(spaces::summarize(&client, &filters, &left))
                .await
            {
                Ok(out) => out,
                Err(_) => {
                    tracing::warn!("spaces::summarize panicked");
                    Vec::new()
                }
            }
        }));
    }

    async fn finished(&mut self) -> Option<Vec<SpaceSummary>> {
        let Some(handle) = self.task.as_mut() else {
            return std::future::pending().await;
        };
        let res = handle.await;
        self.task = None;
        res.ok()
    }

    fn finish_and_reschedule(
        &mut self,
        client: &Client,
        filters: &Vector<matrix_sdk_ui::spaces::SpaceFilter>,
        left: &left::LeftRooms,
    ) {
        if self.dirty {
            self.spawn(client, filters, left);
        }
    }

    fn cancel(&mut self) {
        self.dirty = false;
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for SpacesSummarizer {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Timeout budgets for off-loop `SyncService` control operations (`A4-8`).
const SYNC_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const SYNC_START_TIMEOUT: Duration = Duration::from_secs(5);
const SYNC_REPAIR_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(target_family = "wasm"))]
type SyncOpFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;
#[cfg(target_family = "wasm")]
type SyncOpFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'static>>;

/// Sequential off-loop runner for `SyncService` control operations (`start`, `stop`,
/// `expire_sessions`, `clear_caches`). Operations chain in FIFO order so a second nudge
/// never aborts an in-flight `stop -> start`; `cancel()` aborts immediately on `Shutdown`,
/// `Logout`, or `Drop` (`A4-8`).
#[derive(Default)]
struct SyncOpRunner {
    tx: Option<tokio::sync::mpsc::Sender<SyncOpFuture>>,
    task: Option<rt::JoinHandle<()>>,
}

impl SyncOpRunner {
    fn enqueue<F>(&mut self, work: F)
    where
        F: std::future::Future<Output = ()> + matrix_sdk::SendOutsideWasm + 'static,
    {
        if self.task.as_ref().is_none_or(|task| task.is_finished()) {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<SyncOpFuture>(16);
            self.tx = Some(tx);
            self.task = Some(rt::spawn(async move {
                while let Some(op) = rx.recv().await {
                    let _ = crate::crash::catch_unwind_future(op).await;
                }
            }));
        }
        if let Some(tx) = &self.tx
            && tx.try_send(Box::pin(work)).is_err()
        {
            tracing::warn!("sync control queue full; dropping redundant op");
        }
    }

    fn cancel(&mut self) {
        self.tx = None;
        if let Some(old) = self.task.take() {
            old.abort();
        }
    }

    /// As [`Self::cancel`], and natively returns once the task has ended: there it may be at
    /// work on another thread right now, where an abort stops it only at its next wait, and
    /// a start it makes then would come during the stop that follows (see [`stop_sync`]).
    /// The browser runs one task at a time, so an aborted task does not run again; and the
    /// stop of a page about to freeze waits for nothing it need not.
    async fn end(&mut self) {
        self.tx = None;
        if let Some(old) = self.task.take() {
            old.abort();
            #[cfg(not(target_family = "wasm"))]
            let _ = old.await;
        }
    }
}

impl Drop for SyncOpRunner {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Waits until `sync` leaves `State::Running` (used after a timed-out `sync.stop()` so
/// `sync.start()` is not called while the supervisor is still `Running`).
async fn wait_sync_not_running(sync: &SyncService) {
    let mut states = sync.state();
    if !matches!(states.get(), State::Running) {
        return;
    }
    while let Some(state) = states.next().await {
        if !matches!(state, State::Running) {
            return;
        }
    }
}

/// Runs a stale-sync restart (`stop` -> optional bounded wait to leave `Running` ->
/// `start`) with explicit timeouts on every step so a stalled `sync.stop()` cannot hang
/// the worker or leave sync stuck `Idle`.
async fn run_nudge_restart<Stop, WaitIdle, Start>(
    stop: Stop,
    wait_not_running: WaitIdle,
    start: Start,
    stop_timeout: Duration,
    start_timeout: Duration,
) where
    Stop: std::future::Future<Output = ()>,
    WaitIdle: std::future::Future<Output = ()>,
    Start: std::future::Future<Output = ()>,
{
    if rt::timeout(stop_timeout, stop).await.is_err() {
        tracing::warn!("sync.stop timed out during nudge");
        let _ = rt::timeout(stop_timeout, wait_not_running).await;
    }
    if rt::timeout(start_timeout, start).await.is_err() {
        tracing::warn!("sync.start timed out during nudge");
    }
}

/// Whether the session loop's watchdog starts a sync again that got no answer for long:
/// only one that runs, and never while the session is paused (a frozen tab) or fenced,
/// when nothing may start the sync.
fn restarts_stalled(running: bool, paused: bool, fenced: bool) -> bool {
    running && !paused && !fenced
}

/// Starts a sync again that runs but got no answer for long (the session loop's
/// watchdog): its request is dropped with the stop. As every stop and start of the
/// worker's, the stop is [`stop_sync`]'s and the start is noted in `started`
/// ([`start_sync`]), so that a stop right after this start (a pause) waits for its loops.
/// Each step bounded, as for a nudge.
async fn restart_stalled(sync: std::sync::Arc<SyncService>, started: SyncStarted) {
    if rt::timeout(SYNC_STOP_TIMEOUT, stop_sync(&sync, &started))
        .await
        .is_err()
    {
        tracing::warn!("sync.stop timed out after a stall");
        let _ = rt::timeout(SYNC_STOP_TIMEOUT, wait_sync_not_running(&sync)).await;
    }
    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
        .await
        .is_err()
    {
        tracing::warn!("sync.start timed out after a stall");
    }
}

/// How often a failed save of refreshed tokens is tried again.
const TOKENS_RETRY: Duration = Duration::from_secs(30);

/// What a save of the session's tokens needs.
#[derive(Clone)]
struct TokenSave {
    paths: Paths,
    client: matrix_sdk::Client,
    passphrase: zeroize::Zeroizing<String>,
    in_keyring: bool,
    keyring_profile: Option<String>,
    writes: TokenWrites,
}

impl TokenSave {
    /// Natively the session file is written whole and flushed to the disk, on the
    /// blocking threads (`session::save_tokens`).
    async fn save(self) -> Result<()> {
        let Some(turn) = self.writes.turn().await else {
            return Ok(());
        };
        session::save_tokens(
            &self.paths,
            &self.client,
            &self.passphrase,
            self.in_keyring,
            self.keyring_profile.as_deref(),
            turn,
        )
        .await
    }
}

/// The writes of one session's tokens, one at a time.
///
/// A write is a step on the blocking threads, which goes on when the task that waits for
/// it is stopped. Were it not waited for at the end of a session, it could put the
/// session as it was into the file after that was marked as ended softly (the next start
/// would take it for a running one), forgotten or deleted.
#[derive(Clone)]
struct TokenWrites(std::sync::Arc<tokio::sync::Semaphore>);

impl Default for TokenWrites {
    fn default() -> Self {
        Self(std::sync::Arc::new(tokio::sync::Semaphore::new(1)))
    }
}

impl TokenWrites {
    /// For one write, to be held until the file is written; `None` once the session has
    /// [ended](Self::end).
    async fn turn(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.0.clone().acquire_owned().await.ok()
    }

    /// Waits for the write that is under way. None begins after this.
    async fn end(&self) {
        let _turn = self.turn().await;
        self.0.close();
    }
}

/// What came of a save of the session's tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokensSave {
    Saved,
    Failed,
    /// Nothing was written: the write fence is up, so the saved session is not this
    /// page's to change. Still to be saved once the fence is down; nothing failed.
    Fenced,
}

/// Runs `save` unless the write fence is up (`fenced`).
async fn save_unless_fenced(
    fenced: impl Fn() -> bool,
    save: impl Future<Output = Result<()>>,
) -> TokensSave {
    if fenced() {
        return TokensSave::Fenced;
    }
    match save.await {
        Ok(()) => TokensSave::Saved,
        // It came up while the save waited for its turn, and the save was refused.
        Err(_) if fenced() => TokensSave::Fenced,
        Err(err) => {
            tracing::error!(
                why = %crate::logsafe::kind_any(&err),
                "could not save refreshed tokens"
            );
            TokensSave::Failed
        }
    }
}

/// Saves the session each time the SDK refreshed its tokens (`save` says whether it
/// worked). A save that failed is tried again every `retry` until one works, and `tell`
/// hears when it starts to fail (`false`) and when it works again (`true`), for the app
/// to say so until then.
#[cfg(test)]
async fn keep_tokens_saved<F: Future<Output = TokensSave>>(
    changes: tokio::sync::broadcast::Receiver<SessionChange>,
    save: impl FnMut() -> F,
    tell: impl Fn(bool),
    retry: Duration,
) {
    let again = Unfenced::never();
    keep_tokens_saved_with_initial(changes, false, again, save, tell, retry).await;
}

/// Runs the token-saver loop, saving immediately when `save_now` is true (after a
/// supervised restart), on every `TokensRefreshed`/`Lagged` broadcast, and after a save that
/// failed or was [fenced](TokensSave::Fenced) every `retry` and when `again` asks for it (the
/// fence came down; with nothing to make up for it saves nothing: the record may have newer
/// tokens than this client by then). Starts with unknown saved state (`None`) so the first
/// save of each saver instance always reports `SessionSaved(saved)` and clears any stale
/// `"session not saved"` status left from an earlier saver or worker. A fenced save is not
/// told: the page is frozen or gone, and nothing went wrong.
async fn keep_tokens_saved_with_initial<F: Future<Output = TokensSave>>(
    mut changes: tokio::sync::broadcast::Receiver<SessionChange>,
    mut save_now: bool,
    mut again: Unfenced,
    mut save: impl FnMut() -> F,
    tell: impl Fn(bool),
    retry: Duration,
) {
    use tokio::sync::broadcast::error::RecvError;
    let mut last_saved: Option<bool> = None;
    // Whether the last save wrote nothing, so that the tokens are still to be saved.
    let mut owed = false;
    loop {
        if save_now {
            save_now = false;
        } else {
            // The time to try again, or being asked to, is a reason to save as good as news.
            let try_again = async {
                if owed {
                    rt::sleep(retry).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            // Being asked comes first: after a freeze the time to try again is often over
            // at the same moment, and one save answers both.
            let change = tokio::select! {
                biased;
                () = again.again() => {
                    if !owed {
                        continue;
                    }
                    None
                }
                change = changes.recv() => Some(change),
                () = try_again => None,
            };
            match change {
                // Having missed news means tokens may have changed: save.
                Some(Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_))) | None => {}
                Some(Ok(SessionChange::UnknownToken { .. })) => continue,
                Some(Err(RecvError::Closed)) => break,
            }
        }
        let outcome = save().await;
        owed = outcome != TokensSave::Saved;
        let saved = match outcome {
            TokensSave::Saved => true,
            TokensSave::Failed => false,
            TokensSave::Fenced => continue,
        };
        if last_saved != Some(saved) {
            last_saved = Some(saved);
            tell(saved);
        }
    }
}

/// When the room list's summary is next made: once for the changes that come within
/// [`ROOMS_SETTLE`] of each other, the first list after a start at once.
#[derive(Default)]
struct RoomsDue {
    /// When it is due, if a change waits for it.
    at: Option<crate::time::Instant>,
    /// Whether rooms came since the start: the summary of the first ones goes at once.
    /// A summary made before them (of no rooms yet) does not count.
    listed: bool,
}

impl RoomsDue {
    /// The list changed at `now`: its summary is due [`ROOMS_SETTLE`] later, unless it
    /// is due already. Changes that come meanwhile wait for the same one; none puts it
    /// off.
    fn soon(&mut self, now: crate::time::Instant) {
        self.at.get_or_insert(now + ROOMS_SETTLE);
    }

    /// Rooms came at `now`: whether the summary is to be made at once, as the first after
    /// a start is (then [`Self::made`]); else as [`Self::soon`].
    fn rooms_came(&mut self, now: crate::time::Instant) -> bool {
        if self.listed {
            self.soon(now);
            return false;
        }
        self.listed = true;
        true
    }

    /// The summary is made now: nothing waits for it.
    fn made(&mut self) {
        self.at = None;
    }
}

/// When the sync was last started, for [`stop_sync`], which waits a moment after it. The
/// session's loop starts the sync, and so do the tasks of [`SyncOpRunner`], so it is shared;
/// [`start_sync`] sets it.
#[derive(Clone)]
struct SyncStarted {
    at: std::sync::Arc<std::sync::Mutex<crate::time::Instant>>,
    /// See [`Self::times`].
    times: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Who hears of each start, in a session.
    outbox: Option<outbox::Outbox>,
}

impl SyncStarted {
    /// As if started now.
    fn now() -> Self {
        let now = crate::time::Instant::now();
        Self {
            at: std::sync::Arc::new(std::sync::Mutex::new(now)),
            times: std::sync::Arc::default(),
            outbox: None,
        }
    }

    /// The same, and this `outbox` hears of each start.
    fn telling(outbox: outbox::Outbox) -> Self {
        Self {
            outbox: Some(outbox),
            ..Self::now()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, crate::time::Instant> {
        self.at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A sync begins, and its first answer may come as soon as it is started: so this is told right
    /// before that. An answer that comes before the word that it began is taken for one of the sync
    /// before.
    fn begins(&self) {
        if let Some(outbox) = &self.outbox {
            outbox.tell(outbox::Input::Restarts);
            outbox.tell(outbox::Input::Began);
        }
        self.times.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many syncs have begun.
    fn times(&self) -> u64 {
        self.times.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Started now.
    fn mark(&self) {
        *self.lock() = crate::time::Instant::now();
    }

    /// How long ago the last start was.
    fn elapsed(&self) -> Duration {
        self.lock().elapsed()
    }

    /// Started at `at` (a test tells a stop the start was long ago).
    #[cfg(test)]
    fn set(&self, at: crate::time::Instant) {
        *self.lock() = at;
    }
}

/// Starts the sync, and notes when in `started`: every start of the worker goes through
/// here, so that [`stop_sync`] knows how long ago the last one was.
async fn start_sync(sync: &SyncService, started: &SyncStarted) {
    // (One that runs is left as it is, and does not begin.)
    if !matches!(sync.state().get(), State::Running) {
        started.begins();
    }
    sync.start().await;
    // The start has spawned the sync's task by now, and awaits nothing after it, so this
    // comes in the same turn: a task aborted later has noted its start all the same. A
    // start that a timeout cut short spawned nothing, and notes nothing.
    started.mark();
}

/// Stops the sync, and returns once both of its loops (the room list's and the
/// encryption's) have ended: no sync request starts after it. `started` is when the sync
/// last started ([`start_sync`]).
///
/// `SyncService::stop` alone can miss (matrix-sdk-ui 0.21.0): the SDK tells each loop to stop
/// on a channel that keeps the word only for a loop that already listens, and a loop
/// listens once it has had its first turn. Stopped right after a start, the word is lost,
/// and `stop` waits for that loop while it syncs on, until the sync fails (a test of
/// `PauseSync`, which came a moment after the start, saw it). So:
/// - on the terminal the stop comes `SYNC_STOP_AGAIN` after the start at the soonest: by
///   then both loops have had their first turn, and listen (not in the browser, see
///   [`STOP_WAITS_AFTER_START`]);
/// - should the room list's loop miss the word all the same, it is told again while the
///   stop is under way, with `RoomListService::stop_sync`. The SDK hides that one from its
///   documentation ("only for testing") but sends just that itself; the SDK is pinned
///   (`=0.21.0`), so a change of it shows here first. Once that loop has ended, the SDK
///   stops the encryption's;
/// - a stop cut short before (by a timeout, or with the task of [`SyncOpRunner`] it ran
///   in) has left the SDK's supervisor ending the loops on its own, and `stop` then finds
///   nothing to stop and returns at once: the sync has stopped only once its state says
///   so, and the room list's loop is told again meanwhile.
///
/// The word told again cannot stop a later start, as no start comes while this runs: a
/// pause, a fence and a session's end first end the tasks that start the sync
/// ([`SyncOpRunner::end`]); a restart and a repair stop the sync in that task, before
/// they start it; a setup that failed stops it before any such task. Only the stop after a
/// crash may meet a start of a task still at work on another thread, and stops that too,
/// as the session is over.
///
/// What remains: the encryption loop's word is the SDK's alone (its `stop_sync` is not
/// public). On the terminal it is lost only when a thread was held up for
/// `SYNC_STOP_AGAIN` right after the start, so that the loop had no turn in that time, or
/// when a start came during the stop after a crash. The browser runs its tasks on one
/// thread, first in, first out: a loop spawned before an event comes has had its first turn
/// by then. A stop whose word is lost so would wait for ever; each caller bounds it:
/// - a pause and a fence (they come from the browser's page): `SYNC_PAUSE_STOP_TIMEOUT`
///   ([`stop_for_pause`]);
/// - a setup that failed, and a crash ([`SyncStopGuard`]): `SYNC_STOP_TIMEOUT`;
/// - a stale sync's restart (`NudgeSync`): `SYNC_STOP_TIMEOUT`, then as long again for the
///   state ([`run_nudge_restart`]); the same for a stalled sync's ([`restart_stalled`]);
/// - a repair by expiry: `SYNC_REPAIR_TIMEOUT`, the expiry included;
/// - a session's end: 2 s.
///
/// Where an earlier stop was cut short, the SDK logs once, when this one finds its
/// supervisor gone, its fixed error "The sync service was not properly started, the
/// supervisor task doesn't exist": expected then, and seen only with the SDK's logs on
/// (`MATRIX_RAT_LOG`).
///
/// Remove this once an SDK release makes a loop's stop channel before the loop's first
/// turn (upstream main of 2026-12-18 still makes it in the loop).
async fn stop_sync(sync: &SyncService, started: &SyncStarted) {
    let running = matches!(sync.state().get(), State::Running | State::Offline);
    if let Some(rest) = stop_wait(STOP_WAITS_AFTER_START, running, started.elapsed()) {
        rt::sleep(rest).await;
    }
    let mut told_again = false;
    let mut stop = std::pin::pin!(sync.stop());
    while rt::timeout(SYNC_STOP_AGAIN, stop.as_mut()).await.is_err() {
        tell_room_list_again(sync, &mut told_again);
    }
    // Ended normally, the stop leaves the sync `Idle`, and this waits for nothing.
    let mut states = sync.state();
    while matches!(states.get(), State::Running | State::Offline) {
        // `None` says the service is gone, and with it its loops.
        if let Ok(None) = rt::timeout(SYNC_STOP_AGAIN, states.next()).await {
            break;
        }
        tell_room_list_again(sync, &mut told_again);
    }
}

/// Whether a stop waits a moment after the sync's start ([`stop_sync`]). Natively a loop
/// can wait for its first turn on a thread that is busy, and the wait gives it that turn.
/// The browser runs its tasks on one thread, first in, first out, so a loop spawned before
/// has had its turn by the time any event comes; there a timer would only hold up the stop
/// of a page about to freeze (a frozen page runs none, a hidden one about once a second),
/// and the loops would sync on into the freeze.
const STOP_WAITS_AFTER_START: bool = cfg!(not(target_family = "wasm"));

/// How long [`stop_sync`] waits before it stops the sync: where stops wait (`waits`), for a
/// sync that runs, what is left of `SYNC_STOP_AGAIN` since its start; else nothing, not
/// even a turn.
fn stop_wait(waits: bool, running: bool, since_start: Duration) -> Option<Duration> {
    if !(waits && running) {
        return None;
    }
    SYNC_STOP_AGAIN
        .checked_sub(since_start)
        .filter(|rest| !rest.is_zero())
}

/// Tells the room list's loop again to stop, for [`stop_sync`]; logs it the first time.
fn tell_room_list_again(sync: &SyncService, told_again: &mut bool) {
    // An error says no loop listens yet, or none any more: told again next time.
    if sync.room_list_service().stop_sync().is_ok() && !*told_again {
        *told_again = true;
        tracing::info!("the sync's stop had not ended the room list's loop; told it again");
    }
}

/// How long a pause's or a fence's stop of the sync is waited for at most
/// ([`stop_for_pause`]).
const SYNC_PAUSE_STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits for `stop` ([`stop_sync`]) at a pause or a fence (`kind` says which), for
/// `SYNC_PAUSE_STOP_TIMEOUT` at most. Past it the worker carries on as paused, with one
/// warning: the fence still keeps it from writing, and a loop that syncs on would write
/// to the store whether the worker waits or not, while a worker that waits for ever would
/// handle no command, not even `Shutdown` or `Abandon`.
///
/// The SDK's supervisor that the timeout cut off still ends the loops on its own, and the
/// state says running until it has: a `ResumeSync` meanwhile starts nothing
/// (`SyncService::start` does nothing while running), and once that supervisor has ended,
/// the session's loop sees the sync idle and starts it again through `retry` (its
/// `sync_state` branch). Ended while still paused, it leaves the resume a start of its own.
async fn stop_for_pause(stop: impl std::future::Future<Output = ()>, kind: &'static str) {
    if rt::timeout(SYNC_PAUSE_STOP_TIMEOUT, stop).await.is_err() {
        tracing::warn!(kind, "the sync did not stop in time; carrying on as paused");
    }
}

/// What made the sync fail, reduced to what may be shown and logged.
fn sync_why(err: &matrix_sdk_ui::sync_service::Error) -> crate::logsafe::Why {
    use crate::logsafe::Why;
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    match err {
        Error::RoomList(room_list_service::Error::SlidingSync(err))
        | Error::EncryptionSync(
            encryption_sync_service::Error::SlidingSync(err)
            | encryption_sync_service::Error::LockError(err)
            | encryption_sync_service::Error::ClientError(err),
        ) => crate::logsafe::kind(err),
        Error::RoomList(room_list_service::Error::EventCache(err)) => {
            crate::logsafe::event_cache(err)
        }
        Error::RoomList(
            room_list_service::Error::UnknownList(_) | room_list_service::Error::RoomNotFound(_),
        ) => Why::Word("room list"),
        Error::Supervisor => Why::Word("sync supervisor"),
    }
}

/// Whether the sync failed in the event cache. matrix-sdk 0.21.0 puts a room's new events
/// into its chain in memory before it stores them (`handle_sync` in its room event cache's
/// state) and keeps them there when the store fails; every later sync of that room then fails
/// against the store ("item not found"), until the event cache starts anew. On an iPhone a
/// reload of the page did that (2026-12-03, agy's Task 211: one aborted IndexedDB
/// transaction was enough).
fn event_cache_failed(err: &matrix_sdk_ui::sync_service::Error) -> bool {
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    let in_cache = |err: &matrix_sdk::Error| {
        matches!(
            err,
            matrix_sdk::Error::EventCache(_) | matrix_sdk::Error::EventCacheStore(_)
        )
    };
    match err {
        Error::RoomList(room_list_service::Error::EventCache(_)) => true,
        Error::RoomList(room_list_service::Error::SlidingSync(err))
        | Error::EncryptionSync(
            encryption_sync_service::Error::SlidingSync(err)
            | encryption_sync_service::Error::LockError(err)
            | encryption_sync_service::Error::ClientError(err),
        ) => in_cache(err),
        Error::RoomList(
            room_list_service::Error::UnknownList(_) | room_list_service::Error::RoomNotFound(_),
        )
        | Error::Supervisor => false,
    }
}

/// The answer a piece of work owes the UI, given once: by [`Self::give`], or, if the
/// work ends without it (the session stopped it, or it was dropped), the one it was
/// made with. So a message or a file whose task is stopped half-way is still answered
/// as not sent, and its text goes back to its conversation instead of waiting for an
/// answer that never comes. The channel counts the answers owed, so that a crash is
/// told only after those of the work it stopped ([`MatrixEventTx::answers_owed`]).
struct Owed {
    events: crate::matrix::MatrixEventTx,
    owed: Option<MatrixEvent>,
}

impl Owed {
    fn new(events: crate::matrix::MatrixEventTx, if_stopped: MatrixEvent) -> Self {
        events.answer_owed();
        Self {
            events,
            owed: Some(if_stopped),
        }
    }

    /// Of something that says by itself what becomes of it: it is only counted.
    fn nothing(events: crate::matrix::MatrixEventTx) -> Self {
        events.answer_owed();
        Self { events, owed: None }
    }

    /// From here on, stopping the work answers nothing.
    fn owe_nothing(&mut self) {
        self.owed = None;
    }

    /// From here on, stopping the work answers with `answer`.
    fn owe(&mut self, answer: MatrixEvent) {
        self.owed = Some(answer);
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        if let Some(answer) = self.owed.take() {
            let _ = self.events.send(answer);
        }
        self.events.answer_given();
    }
}

/// What a message or files stopped half-way are answered with.
const STOPPED: &str = "The connection stopped before it was sent";

/// How the login by a code ended for the worker's loop.
#[cfg(not(target_family = "wasm"))]
enum ByCode {
    LoggedIn(Box<session::ActiveSession>),
    /// Told already; the login screen goes on.
    Ended,
    /// The app is closing.
    Closing,
}

/// Runs the login `request` by a code beside the command channel, to its end: what stops
/// it (the user, the app closing) is passed on to it, and then it is waited for.
#[cfg(not(target_family = "wasm"))]
async fn log_in_by_code(
    paths: &Paths,
    options: &mut WorkerOptions,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    events: &MatrixEventTx,
    client_slot: &ActiveClientSlot,
    request: u64,
    homeserver: &str,
) -> ByCode {
    use session::by_code::{Attempt, NotLoggedIn, Stop, Times, login};
    let (typed, digits) = unbounded_channel();
    let (stopper, stop) = tokio::sync::watch::channel(Stop::No);
    let tell = |step| {
        let _ = events.send(MatrixEvent::LoginQr { request, step });
    };
    // A copy: the setting may change while the login goes on.
    let login_options = *options;
    let login = login(
        Attempt {
            paths,
            homeserver,
            options: &login_options,
            slot: Some(client_slot),
            digits,
            stop,
            times: Times::default(),
        },
        tell,
    );
    tokio::pin!(login);
    let mut closing = false;
    let result = loop {
        tokio::select! {
            biased;
            result = &mut login => break result,
            command = commands.recv(), if !closing => match command {
                Some(MatrixCmd::Shutdown | MatrixCmd::Abandon) | None => {
                    closing = true;
                    stopper.send_replace(Stop::Quit);
                }
                Some(MatrixCmd::CancelLogin) => {
                    stopper.send_replace(Stop::Cancel);
                }
                Some(MatrixCmd::LoginQrDigits { request: of, digits }) => {
                    if of == request {
                        let _ = typed.send(digits);
                    }
                }
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    options.search_history = enabled;
                }
                // Nothing is sent while a login is under way: a message or files go back
                // to their conversation.
                Some(command) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                }
            },
        }
    };
    match result {
        // Complete before it could be stopped: it is there at the next start.
        Ok(active) if closing => {
            session::close(paths, active).await;
            ByCode::Closing
        }
        Ok(active) => ByCode::LoggedIn(Box::new(active)),
        Err(NotLoggedIn { end, left }) => {
            tell(QrLoginStep::Ended { end, left });
            if closing {
                ByCode::Closing
            } else {
                ByCode::Ended
            }
        }
    }
}

/// A message or files handed over while there is no session to send them in (before a
/// login, while one is under way, or while a failed session waits to start again) are
/// answered at once, so that they go back to their conversation (see
/// [`MatrixEvent::TextNotSent`], [`MatrixEvent::EditNotSent`], [`MatrixEvent::FilesNotSent`];
/// a big upload fails, to be tried again). Other commands are left alone: whether `command` was answered.
fn refuse_send(events: &crate::matrix::MatrixEventTx, command: &MatrixCmd, reason: &str) -> bool {
    let inner = if let MatrixCmd::InThread { command, .. } = command {
        command.as_ref()
    } else {
        command
    };
    // Only what sends is answered; the rest waits for nothing.
    let answer = if let MatrixCmd::Send { send, .. } = inner {
        MatrixEvent::TextNotSent {
            send: *send,
            reason: reason.to_owned(),
        }
    } else if let MatrixCmd::Edit { send, .. } = inner {
        MatrixEvent::EditNotSent {
            send: *send,
            reason: reason.to_owned(),
        }
    } else if let MatrixCmd::SendFiles { send, .. } = inner {
        MatrixEvent::FilesNotSent {
            send: *send,
            reason: reason.to_owned(),
        }
    } else if let MatrixCmd::BigUpload(BigUploadCmd::Start {
        upload, attempt, ..
    }) = inner
    {
        MatrixEvent::BigUpload(BigUploadUpdate {
            upload: *upload,
            attempt: *attempt,
            state: BigUploadState::Failed(reason.to_owned()),
        })
    } else {
        return false;
    };
    let _ = events.send(answer);
    true
}

/// Why a message or files are answered as not sent when there is no session.
const NOT_CONNECTED: &str = "Could not send: not connected";
/// Why any command is refused while a session that failed starts again: one wording for
/// all, whatever the toast it ends in.
const RESTARTING: &str = "Connection is restarting";
/// Why a message or files are answered as not sent when they come while this tab is
/// paused (frozen) and too much waits already.
const PAUSED_FULL: &str = "Could not send: this tab is paused";

/// What the room list shows under a room's name: who wrote last, and what.
async fn latest_message(
    room: &RoomListItem,
    direct: bool,
    ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
) -> Option<String> {
    let latest::Latest {
        own,
        sender,
        profile,
        content,
    } = latest::message(room).await?;
    if !own && safety::is_ignored_in(ignored, &sender) {
        return None;
    }
    let text = convert::preview(&content);
    if text.is_empty() {
        return None;
    }
    Some(if own {
        format!("You: {text}")
    } else if direct {
        // In a chat with one person it is clear who wrote.
        text
    } else {
        format!("{}: {text}", convert::display_name(&profile, &sender))
    })
}

/// Registers a sync event handler that marks `room_id` dirty in [`manage::Manager`] on arrival.
fn watch_room_state<Ev>(
    client: &Client,
    refresh: &std::sync::Arc<manage::Refresh>,
) -> matrix_sdk::event_handler::EventHandlerDropGuard
where
    Ev: matrix_sdk::event_handler::SyncEvent + serde::de::DeserializeOwned + Send + Sync + 'static,
{
    let refresh = refresh.clone();
    let handle = client.add_event_handler(move |_ev: Ev, room: matrix_sdk::Room| {
        let refresh = refresh.clone();
        async move {
            manage::bump_refresh(&refresh, room.room_id().as_str());
        }
    });
    client.event_handler_drop_guard(handle)
}

/// The sync's state for the session loop, polled only when it woke: an eyeball
/// subscriber, which keeps a waker on every poll that finds nothing new until the state
/// changes. Polled on every turn of the loop, it kept one more each time, for the whole
/// session (`wakers`).
fn sync_states(
    sync: &SyncService,
) -> crate::wakers::Woken<impl futures::Stream<Item = State> + use<>> {
    crate::wakers::Woken::new(sync.state())
}

/// The room list's state for the session loop, polled only when it woke (an eyeball
/// subscriber, as [`sync_states`] says).
fn list_states(
    sync: &SyncService,
) -> crate::wakers::Woken<
    impl futures::Stream<Item = matrix_sdk_ui::room_list_service::State> + use<>,
> {
    crate::wakers::Woken::new(sync.room_list_service().state())
}

/// The rooms of `room_list` for the session loop (all but those left, `ROOM_PAGE` of
/// them), polled only when they woke.
///
/// The list's page size is an eyeball observable, which the list polls on each of its
/// own polls; a poll that finds no new size keeps a waker until the size changes. It
/// never does here (no page is added or taken away), so it kept one or two of the
/// loop's wakers for every batch of the list, for the whole session. The controller,
/// which holds the observable, is let go of once the filter is set: that closes the
/// observable, whose subscriber then answers that it ended and keeps nothing, and the
/// list keeps the size it has. Nothing else of the controller is needed: the filter is
/// set once, and the list holds the filter's cell itself.
fn room_list_entries(
    room_list: &matrix_sdk_ui::room_list_service::RoomList,
) -> crate::wakers::Woken<
    impl futures::Stream<Item = Vec<matrix_sdk_ui::eyeball_im::VectorDiff<RoomListItem>>> + '_,
> {
    let (entries, controller) = room_list.entries_with_dynamic_adapters(ROOM_PAGE);
    // Nothing is emitted until a filter is set.
    controller.set_filter(Box::new(new_filter_non_left()));
    drop(controller);
    crate::wakers::Woken::new(entries)
}

/// Whether the room list has had an answer from the server in this state.
fn caught_up_in(state: &matrix_sdk_ui::room_list_service::State) -> bool {
    use matrix_sdk_ui::room_list_service::State;
    matches!(state, State::SettingUp | State::Recovering | State::Running)
}

/// Whether the sync service ended because the server no longer takes the session's
/// token, and if so whether it is a soft logout (the device may log in again), as the
/// server said: what `SessionChange::UnknownToken` tells as well.
fn token_rejected(err: &matrix_sdk_ui::sync_service::Error) -> Option<bool> {
    use matrix_sdk::authentication::oauth::OAuthError;
    use matrix_sdk::authentication::oauth::error::{BasicErrorResponseType, RequestTokenError};
    use matrix_sdk::ruma::api::error::ErrorKind;
    use matrix_sdk::{HttpError, RefreshTokenError};
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    let (Error::RoomList(room_list_service::Error::SlidingSync(err))
    | Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err))) = err
    else {
        return None;
    };
    // In a session with a refresh token the SDK refreshes after such an answer; when the
    // server turns the refresh down too, the sync ends with the refresh's error. What
    // counts as turned down is the SDK's own rule (`RefreshTokenError::session_rejection`,
    // which also picks the data it tells as the session change): a 401 "unknown token"
    // says soft or not as a sync's would, an OAuth `invalid_grant` is a hard one. One
    // more is ours, below: a 403 "forbidden". A refresh that just failed (a 502, no
    // network, another OAuth error) is none.
    if let matrix_sdk::Error::Http(http) = err
        && let HttpError::RefreshToken(refresh) = http.as_ref()
    {
        return match refresh {
            RefreshTokenError::MatrixAuth(refused) => {
                let answer = refused.as_client_api_error()?;
                match (
                    answer.status_code.as_u16(),
                    refused.client_api_error_kind()?,
                ) {
                    (401, ErrorKind::UnknownToken(data)) => Some(data.soft_logout),
                    // What Synapse and Tuwunel say of a refresh token that was used
                    // before (a profile put back from an older copy, or a program killed
                    // before it had the new one) or that expired. The SDK takes it for a
                    // refresh that failed and tells no session change, so the sync was
                    // tried again for ever, "offline", with no way to log in. The server
                    // does not say that the device is gone: soft, so that the device and
                    // its store stay.
                    (403, ErrorKind::Forbidden) => Some(true),
                    _ => None,
                }
            }
            RefreshTokenError::OAuth(refused) => matches!(
                refused.as_ref(),
                OAuthError::RefreshToken(RequestTokenError::ServerResponse(answer))
                    if *answer.error() == BasicErrorResponseType::InvalidGrant
            )
            .then_some(false),
            // A session without a refresh token: the SDK never ends a request with this.
            // It hands the request the server's own answer, which the lines below read,
            // and tells the session change with that answer's data, soft or not. Alone
            // it says neither; taken as hard it would forget the store of a device the
            // server only logged out softly, so the session change decides.
            RefreshTokenError::RefreshTokenRequired => None,
        };
    }
    let ErrorKind::UnknownToken(data) = err.client_api_error_kind()? else {
        return None;
    };
    Some(data.soft_logout)
}

/// What the bar says of a sync that is not failing; `answered`: the server has answered since
/// it was started. That it runs means only that its requests go out.
fn sync_status(state: &State, answered: bool) -> SyncStatus {
    match state {
        State::Running if answered => SyncStatus::Synced,
        State::Idle | State::Running => SyncStatus::Connecting,
        State::Offline => SyncStatus::Offline,
        State::Terminated => SyncStatus::Stopped,
        State::Error(err) => SyncStatus::Error(err.to_string()),
    }
}

fn recovery_status(state: RecoveryState) -> RecoveryStatus {
    match state {
        RecoveryState::Unknown => RecoveryStatus::Unknown,
        RecoveryState::Enabled => RecoveryStatus::Ready,
        RecoveryState::Disabled => RecoveryStatus::NotSetUp,
        RecoveryState::Incomplete => RecoveryStatus::NeedsKey,
    }
}

/// What the line of a room is made from: when this has changed, the line is worked out
/// again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PreviewStamp {
    /// The time of the room's latest message.
    latest: Option<matrix_sdk::ruma::MilliSecondsSinceUnixEpoch>,
    /// Whether the room is encrypted, `None` while that is not known: which edit of the
    /// message counts can hang on it (see [`latest::message`]).
    encrypted: Option<bool>,
}

impl PreviewStamp {
    fn of(room: &matrix_sdk::Room) -> Self {
        let state = room.encryption_state();
        Self {
            latest: room.latest_event_timestamp(),
            encrypted: (!state.is_unknown()).then(|| state.is_encrypted()),
        }
    }
}

/// Outcome of one background preview hydration task.
struct PreviewDone {
    room_id: String,
    stamp: PreviewStamp,
    generation: u64,
    line: Option<String>,
}

/// The latest-message lines of the room list. Working one out means loading a profile
/// and reading (maybe decrypting) an event, so [`Self::cached`] is a pure in-memory
/// lookup (never blocking the initial room list), [`Self::hydrate`] fills uncached or
/// updated lines in bounded background batches (top rooms first), and results whose
/// stamp or generation changed meanwhile are dropped. Nothing is done while disabled.
#[derive(Default)]
struct Previews {
    enabled: bool,
    /// Bumped when [`Self::lines`] is invalidated (e.g. ignored-user list changed) or
    /// previews are turned off, so stale in-flight completions are dropped.
    generation: u64,
    /// By room id: what the line was made from, and the line.
    lines: std::collections::HashMap<String, (PreviewStamp, Option<String>)>,
    /// Rooms currently hydrating in [`Self::hydrating`], keyed by room id to the
    /// stamp requested.
    in_flight: std::collections::HashMap<String, PreviewStamp>,
    /// Rooms the SDK has been asked to keep a latest message for.
    listening: std::collections::HashSet<matrix_sdk::ruma::OwnedRoomId>,
    tasks: rt::JoinSet<()>,
    hydrating: rt::JoinSet<PreviewDone>,
}

impl Previews {
    /// Bounded concurrent preview reads so top-of-list rooms fill quickly without
    /// flooding the store or starving `OpenRoom`.
    const HYDRATE_AT_ONCE: usize = 4;

    /// Enables or disables previews, returning `true` when the setting changed.
    /// Turning previews off aborts in-flight hydration tasks and bumps [`Self::generation`].
    fn set_enabled(&mut self, wanted: bool) -> bool {
        if self.enabled == wanted {
            return false;
        }
        self.enabled = wanted;
        if !wanted {
            self.generation = self.generation.wrapping_add(1);
            self.in_flight.clear();
            self.hydrating = rt::JoinSet::new();
        }
        true
    }

    /// Drops all cached and in-flight previews (for example when the ignored-user set
    /// changes) so no stale line can slip back into [`Self::lines`].
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.lines.clear();
        self.in_flight.clear();
        self.hydrating = rt::JoinSet::new();
    }

    /// Asks the SDK, in the background, to track the latest message of the rooms at
    /// the top of the list that it does not track yet.
    fn listen(&mut self, client: &Client, rooms: &Vector<RoomListItem>, left: &left::LeftRooms) {
        while self.tasks.try_join_next().is_some() {}
        if !self.enabled {
            return;
        }
        let new: Vec<_> = rooms
            .iter()
            // Not shown, and not ours any more (see `left`): no slot for those. One that
            // comes back is listened to when it does.
            .filter(|room| !left.gone(room))
            .take(LATEST_ROOMS)
            .map(|room| room.room_id().to_owned())
            .filter(|id| self.listening.insert(id.clone()))
            .collect();
        if new.is_empty() {
            return;
        }
        let client = client.clone();
        self.tasks.spawn(async move {
            // The latest messages come from the event cache, which is always on.
            if cache::of(&client).is_none() {
                return;
            }
            let Some(latest) = client.latest_events().await else {
                return;
            };
            for id in new {
                if let Err(err) = latest.listen_to_room(&id).await {
                    tracing::debug!(why = %crate::logsafe::kind(&err), "no latest message for a room");
                }
            }
        });
    }

    /// Returns the last cached preview line for `room` without doing any store I/O.
    /// Keeps showing the previous line while a newer stamp hydrates so busy rooms
    /// never blink blank on each arriving message; [`Self::invalidate`] clears `lines`
    /// so ignored senders disappear immediately.
    fn cached(&self, room: &RoomListItem) -> Option<String> {
        if !self.enabled {
            return None;
        }
        self.lines
            .get(room.room_id().as_str())
            .and_then(|(_, line)| line.clone())
    }

    /// Resolves when one background preview hydration task finishes; never resolves while
    /// idle so it can sit directly in `tokio::select!`.
    async fn finished(&mut self) -> Option<PreviewDone> {
        if self.hydrating.is_empty() {
            std::future::pending::<()>().await;
        }
        self.hydrating.join_next().await.and_then(Result::ok)
    }

    /// Applies one finished background hydration result against the current `rooms` list,
    /// dropping results whose generation or stamp no longer matches.
    /// Returns `true` when the displayed preview line for that room changed.
    fn took(
        &mut self,
        done: Option<PreviewDone>,
        rooms: &Vector<RoomListItem>,
        left: &left::LeftRooms,
    ) -> bool {
        let Some(done) = done else {
            return false;
        };
        let current_stamp = rooms
            .iter()
            .find(|room| room.room_id().as_str() == done.room_id && !left.gone(room))
            .map(|room| PreviewStamp::of(room));
        self.apply_done(done, current_stamp)
    }

    /// Pure state transition for [`Self::took`], kept separate so unit tests can drive
    /// stale-stamp and generation-mismatch cases directly.
    fn apply_done(&mut self, done: PreviewDone, current_stamp: Option<PreviewStamp>) -> bool {
        if !self.enabled || done.generation != self.generation {
            return false;
        }
        if self.in_flight.get(&done.room_id) == Some(&done.stamp) {
            self.in_flight.remove(&done.room_id);
        }
        let Some(now_stamp) = current_stamp else {
            return false;
        };
        if now_stamp != done.stamp {
            return false;
        }
        let prev_visible = self
            .lines
            .get(&done.room_id)
            .and_then(|(_, line)| line.as_deref());
        let changed = prev_visible != done.line.as_deref();
        self.lines.insert(done.room_id, (now_stamp, done.line));
        changed
    }

    /// Spawns one background preview hydration task wrapped in `catch_unwind_future` so a
    /// panic caches `(stamp, None)` instead of leaving the room uncached and respawning
    /// forever, and never pollutes the worker panic slot.
    fn spawn_hydration<F>(&mut self, room_id: String, stamp: PreviewStamp, work: F)
    where
        F: std::future::Future<Output = Option<String>> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let generation = self.generation;
        self.in_flight.insert(room_id.clone(), stamp);
        self.hydrating.spawn(async move {
            let line = match crate::crash::catch_unwind_future(work).await {
                Ok(line) => line,
                Err(_) => {
                    tracing::warn!("preview hydration panicked; caching empty line for this stamp");
                    None
                }
            };
            PreviewDone {
                room_id,
                stamp,
                generation,
                line,
            }
        });
    }

    /// Drains any already-finished background hydration tasks and spawns up to
    /// [`Self::HYDRATE_AT_ONCE`] new tasks in room-list order (top rooms first, bounded
    /// by [`LATEST_ROOMS`]). Returns `true` if any drained result changed a displayed
    /// preview line. Never awaits store I/O on the session loop.
    fn hydrate(
        &mut self,
        rooms: &Vector<RoomListItem>,
        left: &left::LeftRooms,
        ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
    ) -> bool {
        let mut changed = false;
        while let Some(ended) = self.hydrating.try_join_next() {
            changed |= self.took(ended.ok(), rooms, left);
        }
        if self.hydrating.is_empty() && !self.in_flight.is_empty() {
            // Belt-and-suspenders: if any task ended without returning `PreviewDone`
            // (for example, a panic during drop), cache `(stamp, None)` so `hydrate`
            // cannot respawn it in a tight loop.
            for (room_id, stamp) in self.in_flight.drain() {
                let prev = self.lines.insert(room_id, (stamp, None));
                if prev.and_then(|(_, line)| line).is_some() {
                    changed = true;
                }
            }
        }
        if !self.enabled {
            return changed;
        }
        for room in rooms
            .iter()
            .filter(|room| !left.gone(room))
            .filter(|room| !room.is_space() && room.state() == RoomState::Joined)
            .take(LATEST_ROOMS)
        {
            if self.hydrating.len() >= Self::HYDRATE_AT_ONCE {
                break;
            }
            let stamp = PreviewStamp::of(room);
            let id = room.room_id().as_str();
            if self.lines.get(id).is_some_and(|(seen, _)| *seen == stamp) {
                continue;
            }
            if self.in_flight.get(id) == Some(&stamp) {
                continue;
            }
            let room_id = id.to_owned();
            let room = room.clone();
            let ignored = ignored.clone();
            self.spawn_hydration(room_id, stamp, async move {
                let direct = room.is_direct().await.unwrap_or(false);
                latest_message(&room, direct, &ignored).await
            });
        }
        changed
    }
}

/// [`summarize_rooms`], made on the heap here: what it waits for comes to a future of
/// some 9 KB, and the session loop waits for it at seven places. Each would hold that
/// much in the loop's future and, in a build without optimisation, again on its stack,
/// under every command the worker handles (see
/// `the_future_of_the_session_loop_stays_small`).
fn summarize<'a>(
    rooms: &'a Vector<RoomListItem>,
    previews: &'a Previews,
    names: &'a names::Names,
    ignored: &'a tokio::sync::watch::Receiver<safety::IgnoredSet>,
    left: &'a left::LeftRooms,
    notify_settings: &'a matrix_sdk::notification_settings::NotificationSettings,
    own_members: &'a notify::OwnMembers,
) -> matrix_sdk::BoxFuture<'a, Vec<RoomSummary>> {
    Box::pin(summarize_rooms(
        rooms,
        previews,
        names,
        ignored,
        left,
        notify_settings,
        own_members,
    ))
}

/// Starts what the list of rooms still needs from the store, beyond what [`summarize`] has at hand:
/// the user's own membership in each room, the latest messages and the names. It comes bit by bit,
/// in the background. Whether something new is there already.
fn read_for_the_list(
    client: &Client,
    rooms: &Vector<RoomListItem>,
    left: &left::LeftRooms,
    ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
    own_members: &mut notify::OwnMembers,
    previews: &mut Previews,
    names: &mut names::Names,
) -> bool {
    let more_own = own_members.ensure(rooms, left);
    // The SDK works out a room's latest message only for rooms it was asked to; ask once for each
    // (from the event cache), then hydrate preview lines in bounded background batches (top rooms
    // first).
    previews.listen(client, rooms, left);
    let more_previews = previews.hydrate(rooms, left, ignored);
    names.look(names::still_there(rooms, left), true);
    more_own || more_previews
}

async fn summarize_rooms(
    rooms: &Vector<RoomListItem>,
    previews: &Previews,
    names: &names::Names,
    ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
    left: &left::LeftRooms,
    notify_settings: &matrix_sdk::notification_settings::NotificationSettings,
    own_members: &notify::OwnMembers,
) -> Vec<RoomSummary> {
    let mut summaries = Vec::with_capacity(rooms.len());
    let mut invitations = invited::read(rooms.iter().map(|room| &**room)).await;
    for room in rooms {
        // Left in this session and brought back by a late answer: not a room of ours.
        if left.hides(room) {
            continue;
        }
        // Spaces we are in have their own navigation, they are not chats; an
        // invitation to one, or our request to join one, is answered here.
        if room.is_space() && !matches!(room.state(), RoomState::Invited | RoomState::Knocked) {
            continue;
        }
        let invited = room.state() == RoomState::Invited;
        let knocked = room.state() == RoomState::Knocked;
        let mut invitation = invitations.remove(room.room_id()).filter(|_| invited);
        if invited && invitation.is_none() {
            // It came while the others were read.
            invitation = invited::read_one(room).await;
        }
        let from = invitation.as_ref().map(|invitation| &invitation.by);
        if from.is_some_and(|inviter| safety::is_ignored_in(ignored, inviter)) {
            continue;
        }
        let direct = match invited {
            true => invitation.is_some_and(|invitation| invitation.direct),
            // (Known without a look into the store.)
            false => room.is_direct().await.unwrap_or(false),
        };
        let muted = manage::notification_mode(notify_settings, room).await
            == Some(RoomNotificationMode::Mute);
        let category = if invited {
            RoomCategory::Invite
        } else if knocked {
            RoomCategory::Knock
        } else if room.is_favourite() {
            RoomCategory::Favourite
        } else if room.is_low_priority() {
            RoomCategory::LowPriority
        } else if direct {
            RoomCategory::Person
        } else {
            RoomCategory::Room
        };
        let name = names.of(room);
        // No picture for invitations or unaccepted knocks: fetching one would tell
        // a stranger's server that it was seen, before joining.
        let avatar = if invited || knocked {
            None
        } else if let Some(avatar) = room.avatar_url() {
            Some(avatar)
        } else if let Some(known) = names.known(room).filter(|_| direct) {
            // Somebody who has not accepted yet: the summary does not have them.
            known.picture.clone()
        } else if direct {
            // The other person's picture, known from the room's summary: no members
            // have to be loaded for it.
            match room.heroes().await.as_slice() {
                [other] => other.avatar_url.clone(),
                _ => None,
            }
        } else {
            None
        };
        // Server push-rule counts intentionally remain faithful to `/sync` (so ignored
        // senders still count until marked read): subtracting them reliably would require
        // fetching unread history for every room and would otherwise mask real unread
        // messages sitting before an ignored latest message.
        // What the SDK took in before our membership was known, it counts as neither.
        // Read synchronously from `OwnMembers`'s background cache so `summarize()` never
        // awaits event-cache reads on the hot session loop.
        let (late_notifications, late_mentions) = own_members.cached_late_counts(room);
        let notifications = room.num_unread_notifications() + late_notifications;
        let call_participants = if !invited && !knocked && room.has_active_room_call() {
            let unique: std::collections::HashSet<_> =
                room.active_room_call_participants().into_iter().collect();
            unique.len().max(1)
        } else {
            0
        };
        let mentions = room.num_unread_mentions() + late_mentions;
        // What an invitation's state says of other rooms is not looked at before joining.
        let lineage = if invited || knocked {
            crate::replaced::Lineage::default()
        } else {
            lineage_of(room)
        };
        summaries.push(RoomSummary {
            id: room.room_id().to_string(),
            name: crate::text::sanitize_line(&name),
            category,
            notifications,
            preview: previews.cached(room),
            server_notifications: room.unread_notification_counts().notification_count,
            mention: mentions > 0,
            mentions,
            unread: notifications > 0 || room.num_unread_messages() > 0,
            marked_unread: room.is_marked_unread(),
            avatar: avatar.as_deref().and_then(safety::safe_mxc),
            alias: room
                .canonical_alias()
                .map(|alias| crate::text::sanitize_line(alias.as_str())),
            direct,
            muted,
            encrypted: !matches!(
                room.encryption_state(),
                matrix_sdk::EncryptionState::NotEncrypted
            ),
            call_participants,
            lineage,
        });
    }
    summaries
}

/// The room it continues in and the room it continues, from what the store has of
/// its state (the room list asks for the tombstone and the creation with every room).
fn lineage_of(room: &matrix_sdk::Room) -> crate::replaced::Lineage {
    let tombstone = room.tombstone_content();
    let create = room.create_content();
    let replacement = tombstone
        .as_ref()
        .and_then(|content| content.replacement_room.as_ref())
        .map(|id| id.as_str());
    let predecessor = create
        .as_ref()
        .and_then(|content| content.predecessor.as_ref())
        .map(|previous| previous.room_id.as_str());
    crate::replaced::Lineage::read(
        room.room_id().as_str(),
        tombstone
            .as_ref()
            .map(|content| crate::replaced::TombstoneText {
                replacement,
                body: content.body.as_deref(),
            }),
        predecessor,
        create.as_ref().map(|content| content.creator.as_str()),
    )
}

#[cfg(test)]
mod tests;
