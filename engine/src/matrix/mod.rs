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
/// So long at most the summary of the room list waits while rooms are being opened. The
/// session's loop makes the one and shows the other, and with many rooms, or while the store is
/// busy, a summary takes a phone's page a good part of a second: made first, the messages that
/// are ready would wait for it.
const ROOM_GOES_FIRST: std::time::Duration = std::time::Duration::from_millis(300);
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
                let rooms_now = rt::until(rooms_due.beside(timelines.is_opening()));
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
                        let _ = own_members.ensure(&rooms, left);
                        previews.listen(client, &rooms, left);
                        let _ = previews.hydrate(&rooms, left, &ignored);
                        names.look(names::still_there(&rooms, left), true);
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
                        }
                        let more_own = own_members.ensure(&rooms, left);
                        // The SDK works out a room's latest message only for rooms it was
                        // asked to; ask once for each (from the event cache), then hydrate
                        // preview lines in bounded background batches (top rooms first).
                        previews.listen(client, &rooms, left);
                        let more_previews = previews.hydrate(&rooms, left, &ignored);
                        names.look(names::still_there(&rooms, left), true);
                        if more_own || more_previews {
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
                        let _ = previews.hydrate(&rooms, left, &ignored);
                        rooms_due.soon(crate::time::Instant::now());
                    }
                    recount = own_members.finished() => {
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
                        names.look(names::still_there(&rooms, left), false);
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
                        if previews.set_enabled(wanted) {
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

    /// When the summary is made while a room `is_opening`, or while none is. The room goes first, but
    /// however many are opened one after the other, the summary is late by no more than
    /// [`ROOM_GOES_FIRST`].
    fn beside(&self, is_opening: bool) -> Option<crate::time::Instant> {
        let waits = if is_opening {
            ROOM_GOES_FIRST
        } else {
            std::time::Duration::ZERO
        };
        self.at.map(|at| at + waits)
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
mod tests {
    use super::names::room_display_name;
    use super::*;

    /// A token the server no longer takes ends the session, softly or for good; other
    /// news does not; and a channel of changes that is closed is listened to no more
    /// (it would answer at once, every time).
    #[test]
    fn a_closed_channel_of_session_changes_is_listened_to_no_more() {
        use matrix_sdk::ruma::api::error::UnknownTokenErrorData;
        use tokio::sync::broadcast::error::RecvError;

        let mut open = true;
        let mut soft = UnknownTokenErrorData::new();
        soft.soft_logout = true;
        assert!(matches!(
            on_session_change(Ok(SessionChange::UnknownToken(soft)), &mut open),
            Some(SessionEnd::SoftLogout)
        ));
        assert!(matches!(
            on_session_change(
                Ok(SessionChange::UnknownToken(UnknownTokenErrorData::new())),
                &mut open
            ),
            Some(SessionEnd::Expired)
        ));
        assert!(on_session_change(Ok(SessionChange::TokensRefreshed), &mut open).is_none());
        assert!(on_session_change(Err(RecvError::Lagged(3)), &mut open).is_none());
        assert!(open);

        // What a receiver whose sender is gone answers, again and again.
        let (sender, mut changes) = tokio::sync::broadcast::channel::<SessionChange>(1);
        drop(sender);
        let closed = changes.try_recv().err();
        assert_eq!(
            closed,
            Some(tokio::sync::broadcast::error::TryRecvError::Closed)
        );
        assert!(on_session_change(Err(RecvError::Closed), &mut open).is_none());
        assert!(!open, "a closed channel would be polled on in a spin");
    }

    /// The watchdog starts again only a sync that runs, and never one of a session that is
    /// paused (a frozen tab) or fenced: nothing may start the sync then.
    #[test]
    fn the_watchdog_starts_only_a_running_sync_of_a_session_that_may_write() {
        assert!(restarts_stalled(true, false, false));
        assert!(!restarts_stalled(false, false, false), "not running");
        assert!(!restarts_stalled(true, true, false), "paused");
        assert!(!restarts_stalled(true, false, true), "fenced");
        assert!(!restarts_stalled(true, true, true), "paused and fenced");
    }

    /// Back at the terminal's window, a sync that answered within a long poll (a quiet
    /// account answers every 30 s) is left as it is: switching windows used to stop and
    /// start a sync that was fine, two times in three. One quiet for longer is started
    /// again.
    #[test]
    fn a_sync_that_answered_within_a_long_poll_is_left_alone_when_the_window_is_back() {
        assert!(!should_restart_running_sync(
            Duration::from_secs(15),
            SYNC_FOCUS_STALE
        ));
        assert!(!should_restart_running_sync(
            Duration::from_secs(35),
            SYNC_FOCUS_STALE
        ));
        assert!(should_restart_running_sync(
            Duration::from_secs(40),
            SYNC_FOCUS_STALE
        ));
        // Woken or back online, sooner.
        assert!(should_restart_running_sync(
            Duration::from_secs(15),
            SYNC_NUDGE_STALE
        ));
    }

    #[test]
    fn should_restart_running_sync_requires_stale_interval() {
        assert!(!should_restart_running_sync(
            Duration::from_secs(0),
            SYNC_NUDGE_STALE
        ));
        assert!(!should_restart_running_sync(
            Duration::from_secs(9),
            SYNC_NUDGE_STALE
        ));
        assert!(should_restart_running_sync(
            Duration::from_secs(10),
            SYNC_NUDGE_STALE
        ));
        assert!(should_restart_running_sync(
            Duration::from_secs(30),
            SYNC_NUDGE_STALE
        ));
    }

    /// The future of the session loop stays small. It is the bottom of the stack of
    /// every command the worker handles, and whatever it waits for inline (for
    /// `Timelines::handle` among them: see `the_futures_of_handling_a_command_stay_small`
    /// in `rooms`) is part of it, and, in a build without optimisation, again on its
    /// stack for each place that waits.
    ///
    /// Measured in 1.6 (debug, x86-64): 21.3 KB and 261 KB of stack, with the
    /// timeline's build inline in `handle` and the room list's summaries (9 KB) waited
    /// for at seven places. With both on the heap: 9.3 KB and 86 KB. The budget leaves
    /// room to grow, and fails if a wait of either size comes back.
    #[tokio::test]
    async fn the_future_of_the_session_loop_stays_small() {
        const BUDGET: usize = 12 * 1024;
        // Only measured: nothing is polled, so no file is opened and nothing is asked
        // of the server.
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (_commands, command_rx) = unbounded_channel();
        let (events, _events) = crate::matrix::matrix_event_channel();
        let nowhere = std::env::temp_dir().join("matrix-rat-never-opened");
        let mut worker = Worker {
            paths: Paths {
                config_dir: nowhere.join("config"),
                data_dir: nowhere.join("data"),
                log_dir: nowhere.join("log"),
                runtime_dir: nowhere.join("run"),
                profile: "it".into(),
            },
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: command_rx,
            events,
            fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            #[cfg(not(target_family = "wasm"))]
            client_slot: ActiveClientSlot::default(),
            ended: Ended::default(),
        };
        let active = session::ActiveSession {
            client,
            passphrase: String::new(),
            in_keyring: false,
            keyring_profile: None,
            crypto: Default::default(),
            target: ReauthTarget {
                homeserver: String::new(),
                user_id: String::new(),
                device_id: String::new(),
                kind: ReauthKind::Password,
                client_id: None,
            },
        };
        let left = left::LeftRooms::default();
        let writes = TokenWrites::default();
        let session = worker.run_session(&active, None, &left, &writes);
        let size = std::mem::size_of_val(&session);
        drop(session);
        assert!(
            size <= BUDGET,
            "the future of the session loop is {size} bytes, over {BUDGET}: put what it waits for on the heap"
        );
    }

    /// The app always has the back-pagination queue, so that search history turned on
    /// in the middle of a session fetches; `serve` has neither.
    #[test]
    fn the_app_always_has_the_queue_and_serve_never() {
        for setting in [true, false] {
            let app = WorkerOptions::app(SecretStoreMode::File, setting);
            assert!(app.back_pagination);
            assert_eq!(app.search_history, setting);
        }
        let agent = WorkerOptions::agent(SecretStoreMode::Keyring);
        assert!(!agent.back_pagination);
        assert!(!agent.search_history);
        assert_eq!(agent.secret_store, SecretStoreMode::Keyring);
    }

    /// A sync that ended on a token the server no longer takes ends the session as the
    /// session change would (signing in again, or again on this device for a soft
    /// logout); any other sync error does not.
    #[test]
    fn a_sync_that_ends_on_a_rejected_token_ends_the_session() {
        use matrix_sdk::reqwest::StatusCode;
        use matrix_sdk::ruma::api::error::{
            ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody, UnknownTokenErrorData,
        };
        use matrix_sdk_ui::sync_service::Error;
        use matrix_sdk_ui::{encryption_sync_service, room_list_service};

        let refused = |status: StatusCode, kind: ErrorKind| {
            let answer = ErrorBody::Standard(StandardErrorBody::new(kind, "no".to_owned()))
                .into_error(status);
            matrix_sdk::Error::from(matrix_sdk::HttpError::from(FromHttpResponseError::Server(
                matrix_sdk::RumaApiError::MatrixError(answer),
            )))
        };
        let token = |soft_logout: bool| {
            let mut data = UnknownTokenErrorData::new();
            data.soft_logout = soft_logout;
            refused(StatusCode::UNAUTHORIZED, ErrorKind::UnknownToken(data))
        };
        let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
        let keys = |err| Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err));

        assert_eq!(token_rejected(&rooms(token(false))), Some(false));
        assert_eq!(token_rejected(&keys(token(false))), Some(false));
        assert_eq!(token_rejected(&rooms(token(true))), Some(true));
        // The refresh after it turned down as well (it was taken for a sync that just
        // failed, retried as one until the session change came); one that failed is not.
        let refresh = |refused: matrix_sdk::Error| {
            let matrix_sdk::Error::Http(refused) = refused else {
                unreachable!()
            };
            matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(
                matrix_sdk::RefreshTokenError::MatrixAuth(std::sync::Arc::new(*refused)),
            ))
        };
        assert_eq!(token_rejected(&rooms(refresh(token(true)))), Some(true));
        assert_eq!(token_rejected(&keys(refresh(token(false)))), Some(false));
        assert_eq!(
            token_rejected(&rooms(refresh(refused(
                StatusCode::BAD_GATEWAY,
                ErrorKind::Unknown
            )))),
            None
        );
        let mut data = UnknownTokenErrorData::new();
        data.soft_logout = true;
        assert_eq!(
            token_rejected(&rooms(refresh(refused(
                StatusCode::BAD_REQUEST,
                ErrorKind::UnknownToken(data)
            )))),
            None,
            "a 401 only, as the SDK has it"
        );
        // A refresh token used before, as Synapse and Tuwunel answer it: soft, the device
        // may still be there. A 403 of something in between (a proxy) is not Matrix's.
        assert_eq!(
            token_rejected(&rooms(refresh(refused(
                StatusCode::FORBIDDEN,
                ErrorKind::Forbidden
            )))),
            Some(true)
        );
        assert_eq!(
            token_rejected(&keys(refresh(refused(
                StatusCode::FORBIDDEN,
                ErrorKind::Forbidden
            )))),
            Some(true)
        );
        assert_eq!(
            token_rejected(&rooms(refresh(refused(
                StatusCode::FORBIDDEN,
                ErrorKind::Unknown
            )))),
            None
        );
        // An OAuth refresh the server turned down (`invalid_grant`) is a hard logout, as
        // the SDK tells it; any other OAuth failure is none.
        let oauth = |kind: matrix_sdk::authentication::oauth::error::BasicErrorResponseType| {
            use matrix_sdk::authentication::oauth::error::{
                RequestTokenError, StandardErrorResponse,
            };
            matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(
                matrix_sdk::RefreshTokenError::OAuth(std::sync::Arc::new(
                    matrix_sdk::authentication::oauth::OAuthError::RefreshToken(
                        RequestTokenError::ServerResponse(StandardErrorResponse::new(
                            kind, None, None,
                        )),
                    ),
                )),
            ))
        };
        {
            use matrix_sdk::authentication::oauth::error::BasicErrorResponseType as Kind;
            assert_eq!(
                token_rejected(&rooms(oauth(Kind::InvalidGrant))),
                Some(false)
            );
            assert_eq!(
                token_rejected(&keys(oauth(Kind::InvalidGrant))),
                Some(false)
            );
            assert_eq!(token_rejected(&rooms(oauth(Kind::InvalidRequest))), None);
            assert_eq!(token_rejected(&rooms(oauth(Kind::InvalidClient))), None);
        }
        // A session without a refresh token: the request ends with the server's own
        // answer, whose data counts (here: soft); alone, the refresh's "no refresh token"
        // is left to the session change.
        assert_eq!(token_rejected(&rooms(token(true))), Some(true));
        assert_eq!(
            token_rejected(&rooms(matrix_sdk::Error::from(
                matrix_sdk::HttpError::RefreshToken(
                    matrix_sdk::RefreshTokenError::RefreshTokenRequired
                )
            ))),
            None
        );
        assert_eq!(
            token_rejected(&rooms(refused(StatusCode::FORBIDDEN, ErrorKind::Forbidden))),
            None
        );
        assert_eq!(
            token_rejected(&rooms(matrix_sdk::Error::InsufficientData)),
            None
        );
        assert_eq!(token_rejected(&Error::Supervisor), None);
    }

    /// What the bar's retry and Settings get to know of a sync's failure: a few safe words,
    /// whichever of the two syncs failed, and nothing of the error's text.
    #[test]
    fn a_failed_sync_is_told_in_a_few_safe_words() {
        use matrix_sdk::reqwest::StatusCode;
        use matrix_sdk::ruma::api::error::{
            ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody,
        };
        use matrix_sdk_ui::sync_service::Error;
        use matrix_sdk_ui::{encryption_sync_service, room_list_service};

        let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
        let keys = |err| Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err));
        let stored = || {
            matrix_sdk::Error::StateStore(Box::new(matrix_sdk::StoreError::backend(
                std::io::Error::other(
                    "DomException TransactionInactiveError (0): !secret:example.org",
                ),
            )))
        };
        let answer = ErrorBody::Standard(StandardErrorBody::new(
            ErrorKind::Unknown,
            "@alice:example.org broke it".to_owned(),
        ))
        .into_error(StatusCode::BAD_GATEWAY);
        let refused = matrix_sdk::Error::from(matrix_sdk::HttpError::from(
            FromHttpResponseError::Server(matrix_sdk::RumaApiError::MatrixError(answer)),
        ));
        // agy's (Task 211): the browser's event cache holds a chunk its store never got.
        let missed = || {
            matrix_sdk::Error::EventCache(Box::new(
                matrix_sdk::event_cache::EventCacheError::Storage(
                    matrix_sdk_base::event_cache::store::EventCacheStoreError::InvalidData {
                        details: "item not found".to_owned(),
                    },
                ),
            ))
        };
        assert!(event_cache_failed(&rooms(missed())));
        assert!(!event_cache_failed(&rooms(stored())));
        assert!(!event_cache_failed(&Error::Supervisor));
        for (err, expected) in [
            (rooms(stored()), "store: TransactionInactiveError"),
            (keys(stored()), "store: TransactionInactiveError"),
            (rooms(missed()), "event cache: item not found"),
            (rooms(refused), "HTTP 502 M_UNKNOWN"),
            (
                Error::RoomList(room_list_service::Error::UnknownList(
                    "!secret:example.org".to_owned(),
                )),
                "room list",
            ),
            (Error::Supervisor, "sync supervisor"),
        ] {
            let why = sync_why(&err).to_string();
            assert_eq!(why, expected);
            assert!(!why.contains("secret") && !why.contains("alice"), "{why}");
        }
    }

    #[tokio::test]
    async fn no_latest_message_is_followed_for_a_room_left_here() {
        use matrix_sdk::ruma::room_id;

        let (kept, gone) = (room_id!("!kept:localhost"), room_id!("!gone:localhost"));
        let client = left::testing::Server {
            joined: vec![kept.as_str(), gone.as_str()],
            ..left::testing::Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = left::LeftRooms::default();
        left.mark(gone);
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };
        previews.listen(&client, &rooms, &left);
        assert!(previews.listening.contains(kept));
        assert!(!previews.listening.contains(gone));
    }

    /// Waits until the SDK has worked out `room`'s latest message. A sync only asks for
    /// it: the SDK's own task reads the event cache and stores the message in the room's
    /// info a moment later. A preview hydrated before then has no message to show, and
    /// its stamp is out of date as soon as the SDK has one (`Previews::took` drops it).
    async fn until_latest_message_known(room: &matrix_sdk::Room) {
        let mut info = room.subscribe_info();
        let known = async {
            while room.latest_event_timestamp().is_none() {
                info.next().await.expect("the room's info is gone");
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), known)
            .await
            .expect("the SDK never worked out the room's latest message");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn first_summarize_comes_before_any_preview_read_then_background_pass_fills_lines() {
        use super::spaces::fake;
        let mut chat = fake::joined(false, vec![]);
        chat["timeline"]["events"] = serde_json::json!([{
            "type": "m.room.message",
            "event_id": "$m1",
            "sender": "@bob:localhost",
            "origin_server_ts": 1_700_000_000_000u64,
            "content": { "msgtype": "m.text", "body": "hello from sync" },
        }]);
        let server = fake::Server::start(serde_json::json!({
            "join": { "!chat:localhost": chat },
        }))
        .await;
        let client = fake::client(&server).await;
        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        assert_eq!(rooms.len(), 1);
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let left = left::LeftRooms::default();
        let settings = client.notification_settings().await;
        let own_members = notify::OwnMembers::default();
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };

        // First summary emits immediately from in-memory metadata without awaiting any
        // preview store read, even when previews are already enabled.
        let first = summarize(
            &rooms,
            &previews,
            &names::Names::default(),
            &ignored,
            &left,
            &settings,
            &own_members,
        )
        .await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, "!chat:localhost");
        assert_eq!(first[0].preview, None);
        assert!(previews.lines.is_empty());
        assert!(previews.hydrating.is_empty());

        // Background hydration computes the preview off the loop and updates the cache,
        // once the SDK knows the latest message (the session loop hydrates again when
        // the room list tells it so).
        until_latest_message_known(&rooms[0]).await;
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert_eq!(previews.hydrating.len(), 1);
        let done = previews.finished().await;
        assert!(previews.took(done, &rooms, &left));
        assert!(previews.in_flight.is_empty());

        let second = summarize(
            &rooms,
            &previews,
            &names::Names::default(),
            &ignored,
            &left,
            &settings,
            &own_members,
        )
        .await;
        assert_eq!(second[0].preview.as_deref(), Some("bob: hello from sync"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn preview_keeps_previous_line_while_new_stamp_hydrates() {
        use super::spaces::fake;
        use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;

        let mut chat = fake::joined(false, vec![]);
        chat["timeline"]["events"] = serde_json::json!([{
            "type": "m.room.message",
            "event_id": "$m2",
            "sender": "@bob:localhost",
            "origin_server_ts": 1_700_000_002_000u64,
            "content": { "msgtype": "m.text", "body": "newest message" },
        }]);
        let server = fake::Server::start(serde_json::json!({
            "join": { "!chat:localhost": chat },
        }))
        .await;
        let client = fake::client(&server).await;
        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let left = left::LeftRooms::default();
        let settings = client.notification_settings().await;
        let own_members = notify::OwnMembers::default();
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };
        // Seed an older stamp and line (as from the previous message before the new one).
        let old_stamp = PreviewStamp {
            latest: Some(MilliSecondsSinceUnixEpoch(1_000u32.into())),
            ..PreviewStamp::of(&rooms[0])
        };
        until_latest_message_known(&rooms[0]).await;
        assert_ne!(PreviewStamp::of(&rooms[0]), old_stamp);
        previews.lines.insert(
            "!chat:localhost".into(),
            (old_stamp, Some("alice: earlier".into())),
        );

        // Before the background pass finishes, the room keeps showing its previous line
        // rather than blinking blank.
        let before = summarize(
            &rooms,
            &previews,
            &names::Names::default(),
            &ignored,
            &left,
            &settings,
            &own_members,
        )
        .await;
        assert_eq!(before[0].preview.as_deref(), Some("alice: earlier"));

        // Hydrating the new stamp replaces it with the new message's line.
        let _ = previews.hydrate(&rooms, &left, &ignored);
        let done = previews.finished().await;
        assert!(previews.took(done, &rooms, &left));
        let after = summarize(
            &rooms,
            &previews,
            &names::Names::default(),
            &ignored,
            &left,
            &settings,
            &own_members,
        )
        .await;
        assert_eq!(after[0].preview.as_deref(), Some("bob: newest message"));
    }

    /// Has the SDK take `latest` for the latest message of `room`.
    async fn has_latest(
        room: &matrix_sdk::Room,
        latest: &matrix_sdk::deserialized_responses::TimelineEvent,
    ) {
        use matrix_sdk::latest_events::LatestEventValue;
        use matrix_sdk_base::RoomInfoNotableUpdateReasons;

        let latest = LatestEventValue::Remote(latest.clone());
        room.update_room_info(|mut info| {
            info.set_latest_event(latest);
            (info, RoomInfoNotableUpdateReasons::NONE)
        })
        .await;
    }

    /// It is known from now on whether `room` is encrypted.
    async fn encryption_is_known(room: &matrix_sdk::Room) {
        use matrix_sdk_base::RoomInfoNotableUpdateReasons;

        room.update_room_info(|mut info| {
            info.mark_encryption_state_synced();
            (info, RoomInfoNotableUpdateReasons::NONE)
        })
        .await;
    }

    /// The room list's line of `room` when the SDK takes `latest` for its latest message.
    async fn line_of(
        room: &matrix_sdk::Room,
        latest: &matrix_sdk::deserialized_responses::TimelineEvent,
    ) -> Option<String> {
        has_latest(room, latest).await;
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        latest_message(&RoomListItem::from(room.clone()), false, &ignored).await
    }

    /// The rooms of [`sealed_and_open`].
    fn sealed_and_open_rooms() -> serde_json::Value {
        use super::spaces::fake;
        use serde_json::json;

        let encryption = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
        let encryption = fake::state("m.room.encryption", "", encryption);
        json!({ "join": {
            "!sealed:localhost": fake::joined(false, vec![encryption]),
            "!open:localhost": fake::joined(false, vec![]),
        } })
    }

    /// An encrypted room and one that is not, which is not known yet (`!sealed:localhost`,
    /// `!open:localhost`).
    async fn sealed_and_open() -> (super::spaces::fake::Server, Client) {
        use super::spaces::fake;

        let server = fake::Server::start(sealed_and_open_rooms()).await;
        let client = fake::client(&server).await;
        (server, client)
    }

    /// What the room list shows of a message that was edited is what the timeline shows,
    /// whichever edit the SDK took for the latest message.
    #[tokio::test]
    async fn a_line_shows_only_the_edits_that_count() {
        use super::search::testing::Came::{Encrypted, InTheClear};
        use super::search::testing::{edit, event, keep, message, text};
        use matrix_sdk::ruma::room_id;

        let (_server, client) = sealed_and_open().await;
        let is = |says: &str| Some(format!("ann: {says}"));
        let sent = message("$1", text("as sent"));
        let edited = event(&edit("$2", "$1", 2_000, text("as edited")), Encrypted);
        let in_the_clear = event(&edit("$3", "$1", 3_000, text("in the clear")), InTheClear);

        let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
        let kept = [event(&sent, Encrypted), in_the_clear.clone()];
        keep(&sealed, &kept).await;
        assert_eq!(line_of(&sealed, &kept[0]).await, is("as sent"));
        assert_eq!(line_of(&sealed, &in_the_clear).await, is("as sent"));
        // An older one that counts is not hidden by it.
        keep(&sealed, std::slice::from_ref(&edited)).await;
        assert_eq!(line_of(&sealed, &in_the_clear).await, is("as edited"));
        assert_eq!(line_of(&sealed, &edited).await, is("as edited"));

        let open = client.get_room(room_id!("!open:localhost")).unwrap();
        keep(&open, &[event(&sent, InTheClear), in_the_clear.clone()]).await;
        assert_eq!(line_of(&open, &in_the_clear).await, is("in the clear"));
    }

    /// Where the message is not to be found, how the edit came is all there is to go by.
    #[tokio::test]
    async fn a_line_shows_an_edit_of_a_message_not_found_if_it_came_as_the_room_has_them() {
        use super::search::testing::Came::{Encrypted, InTheClear};
        use super::search::testing::{edit, event, text};
        use matrix_sdk::ruma::room_id;

        let (_server, client) = sealed_and_open().await;
        let is = |says: &str| Some(format!("ann: {says}"));
        let edited = event(&edit("$2", "$1", 2_000, text("as edited")), Encrypted);
        let in_the_clear = event(&edit("$3", "$1", 3_000, text("in the clear")), InTheClear);

        let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
        assert_eq!(line_of(&sealed, &edited).await, is("as edited"));
        assert_eq!(line_of(&sealed, &in_the_clear).await, None);
        // Whether this room is encrypted is not known yet, then it is known not to be.
        let open = client.get_room(room_id!("!open:localhost")).unwrap();
        assert_eq!(line_of(&open, &in_the_clear).await, None);
        encryption_is_known(&open).await;
        assert_eq!(line_of(&open, &in_the_clear).await, is("in the clear"));
    }

    /// While it is not known whether a room is encrypted, a line can hang on it: it is worked
    /// out again once that is known, and not before.
    #[tokio::test]
    async fn a_line_is_worked_out_again_once_it_is_known_whether_the_room_is_encrypted() {
        use super::search::testing::Came::InTheClear;
        use super::search::testing::{edit, event, text};
        use matrix_sdk::ruma::room_id;

        let (_server, client) = sealed_and_open().await;
        let open = client.get_room(room_id!("!open:localhost")).unwrap();
        // (Its message is not to be found.)
        let in_the_clear = event(&edit("$2", "$1", 2_000, text("in the clear")), InTheClear);
        has_latest(&open, &in_the_clear).await;
        let rooms: Vector<RoomListItem> = [RoomListItem::from(open.clone())].into_iter().collect();
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let left = left::LeftRooms::default();
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };

        let _ = previews.hydrate(&rooms, &left, &ignored);
        let done = previews.finished().await;
        let _ = previews.took(done, &rooms, &left);
        assert_eq!(previews.cached(&rooms[0]), None);
        // The room list tells of the room for many reasons.
        for _ in 0..3 {
            let _ = previews.hydrate(&rooms, &left, &ignored);
            assert!(previews.hydrating.is_empty(), "nothing has changed");
        }

        encryption_is_known(&open).await;
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert_eq!(previews.hydrating.len(), 1, "it is known now");
        let done = previews.finished().await;
        assert!(previews.took(done, &rooms, &left));
        assert_eq!(
            previews.cached(&rooms[0]).as_deref(),
            Some("ann: in the clear")
        );
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert!(previews.hydrating.is_empty(), "nothing has changed");
    }

    /// A message that cannot be decrypted was encrypted, whatever is known of its room.
    #[tokio::test]
    async fn a_line_shows_no_edit_in_the_clear_of_a_message_that_cannot_be_decrypted() {
        use super::search::testing::Came::{Encrypted, InTheClear};
        use super::search::testing::{edit, event, keep, locked, text};
        use matrix_sdk::ruma::room_id;

        let (_server, client) = sealed_and_open().await;
        let is = |says: &str| Some(format!("ann: {says}"));
        let edited = edit("$2", "$1", 2_000, text("as edited"));
        let mut by_bob = edit("$3", "$1", 2_000, text("as edited by bob"));
        by_bob["sender"] = "@bob:localhost".into();
        let in_the_clear = event(&edit("$4", "$1", 3_000, text("in the clear")), InTheClear);

        let open = client.get_room(room_id!("!open:localhost")).unwrap();
        encryption_is_known(&open).await;
        for id in ["!open:localhost", "!sealed:localhost"] {
            let room = client.get_room(id.try_into().unwrap()).unwrap();
            keep(&room, &[locked("$1"), in_the_clear.clone()]).await;
            let lines = [
                line_of(&room, &in_the_clear).await,
                line_of(&room, &event(&by_bob, Encrypted)).await,
                line_of(&room, &event(&edited, Encrypted)).await,
            ];
            let wanted = [
                is("encrypted message"),
                is("encrypted message"),
                is("as edited"),
            ];
            assert_eq!(lines, wanted, "{id}");
        }
    }

    /// An edit that counts is shown also where the cache has only the message it is of.
    #[tokio::test]
    async fn a_line_shows_an_edit_that_counts_though_the_cache_does_not_have_it() {
        use super::search::testing::Came::{Encrypted, InTheClear};
        use super::search::testing::{edit, event, keep, message, text};
        use matrix_sdk::ruma::room_id;

        let (_server, client) = sealed_and_open().await;
        let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
        keep(
            &sealed,
            &[event(&message("$1", text("as sent")), Encrypted)],
        )
        .await;
        let edited = edit("$2", "$1", 2_000, text("as edited"));
        for (came, says) in [(Encrypted, "ann: as edited"), (InTheClear, "ann: as sent")] {
            let line = line_of(&sealed, &event(&edited, came)).await;
            assert_eq!(line.as_deref(), Some(says));
        }
    }

    /// Who wrote it and what it says are of one event, also when the next one comes while
    /// the line is worked out (that one gets a line of its own).
    #[test]
    fn a_line_is_made_of_one_event_though_the_next_one_comes_meanwhile() {
        use super::search::testing::Came::{Encrypted, InTheClear};
        use super::search::testing::{edit, event, keep, message, text};
        use super::spaces::fake;
        use matrix_sdk::ruma::room_id;

        let folder = std::env::temp_dir().join(format!(
            "matrix-rat-line-of-one-event-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        // The databases are read in the runtime's blocking threads. There is one: while the
        // test has it, whatever asks a database waits.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let lines = runtime.block_on(async {
            let server = fake::Server::start(sealed_and_open_rooms()).await;
            let client = fake::client_with_databases(&server, &folder).await;
            let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
            let sent = event(&message("$1", text("as sent")), Encrypted);
            let in_the_clear = event(&edit("$2", "$1", 2_000, text("in the clear")), InTheClear);
            let mut hello = message("$3", text("hello"));
            hello["sender"] = "@bob:localhost".into();
            let hello = event(&hello, Encrypted);
            keep(&sealed, &[sent, in_the_clear.clone(), hello.clone()]).await;

            let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
            let item = RoomListItem::from(sealed.clone());
            let mut lines = Vec::new();
            for (latest, next) in [(&in_the_clear, &hello), (&hello, &in_the_clear)] {
                has_latest(&sealed, latest).await;
                let (go_on, wait) = std::sync::mpsc::channel::<()>();
                let held = tokio::task::spawn_blocking(move || wait.recv());
                let mut line = Box::pin(latest_message(&item, false, &ignored));
                assert!(
                    futures::poll!(line.as_mut()).is_pending(),
                    "it asks no database: this test shows nothing"
                );
                has_latest(&sealed, next).await;
                drop(go_on);
                let _ = held.await;
                lines.push(line.await.unwrap());
            }
            lines
        });
        drop(runtime);
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(lines, ["ann: as sent", "bob: hello"]);
    }

    /// The session loop hydrates a room's line as soon as the room list has the room,
    /// which can be before the SDK has worked out the room's latest message. That line
    /// is empty, and it is filled in once the SDK has the message: the stamp it was kept
    /// for has moved on (the room list tells the session loop, which hydrates again).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_line_hydrated_before_the_sdk_knew_the_latest_message_is_filled_in_once_it_does() {
        use super::spaces::fake;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // The first sync brings the room without a message; every later one brings one.
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            serde_json::json!({ "join": { "!chat:localhost": fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let message = serde_json::json!({
                    "type": "m.room.message",
                    "event_id": "$later",
                    "sender": "@bob:localhost",
                    "origin_server_ts": 1_700_000_005_000u64,
                    "content": { "msgtype": "m.text", "body": "hello later" },
                });
                Some(fake::Reply::Json(
                    serde_json::json!({
                        "next_batch": "s2",
                        "rooms": { "join": { "!chat:localhost": {
                            "timeline": { "events": [message], "limited": false },
                        } } },
                    })
                    .to_string(),
                ))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let left = left::LeftRooms::default();
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };

        // No message yet: no line, kept for the room's stamp, and not asked for again
        // while the stamp stays.
        let stamp = PreviewStamp::of(&rooms[0]);
        assert_eq!(stamp.latest, None);
        let _ = previews.hydrate(&rooms, &left, &ignored);
        let done = previews.finished().await;
        assert!(!previews.took(done, &rooms, &left));
        assert_eq!(previews.lines.get("!chat:localhost"), Some(&(stamp, None)));
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert!(previews.hydrating.is_empty());

        // The message comes, the SDK works it out, and the next pass fills the line in.
        client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
        until_latest_message_known(&rooms[0]).await;
        let _ = previews.hydrate(&rooms, &left, &ignored);
        let done = previews.finished().await;
        assert!(previews.took(done, &rooms, &left));
        assert_eq!(
            previews.cached(&rooms[0]).as_deref(),
            Some("bob: hello later")
        );
    }

    /// A4-3: A panicking preview hydration task for `!a:example` caches `(stamp, None)`
    /// rather than leaving the room uncached and immediately respawning forever.
    #[tokio::test(flavor = "multi_thread")]
    async fn panicked_preview_hydration_caches_none_and_does_not_respawn() {
        use super::spaces::fake;

        let chat = fake::joined(false, vec![]);
        let server = fake::Server::start(serde_json::json!({
            "join": { "!a:example": chat },
        }))
        .await;
        let client = fake::client(&server).await;
        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        assert_eq!(rooms.len(), 1);
        let stamp = PreviewStamp::of(&rooms[0]);
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let left = left::LeftRooms::default();
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };

        // 1. Panic inside `spawn_hydration` is caught and records `(stamp, None)`.
        previews.spawn_hydration("!a:example".to_owned(), stamp, async {
            panic!("synthetic preview panic");
        });
        assert_eq!(previews.hydrating.len(), 1);
        let done = previews.finished().await;
        assert!(done.is_some());
        let _ = previews.took(done, &rooms, &left);
        assert_eq!(previews.lines.get("!a:example"), Some(&(stamp, None)));
        assert!(previews.in_flight.is_empty());

        // Subsequent `hydrate` sees `(stamp, None)` cached and does NOT respawn `!a:example`.
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert!(
            previews.hydrating.is_empty(),
            "panicked preview room must not respawn for the same stamp"
        );

        // 2. Belt-and-suspenders: even an uncaught panic directly in `hydrating` records
        // `(stamp, None)` instead of respawning forever.
        previews.lines.clear();
        previews.in_flight.insert("!a:example".to_owned(), stamp);
        previews.hydrating.spawn(async {
            panic!("uncaught raw hydration panic");
        });
        let done = previews.finished().await;
        assert!(done.is_none());
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert!(
            previews.hydrating.is_empty(),
            "uncaught hydration panic must not respawn in a tight loop"
        );
        assert_eq!(previews.lines.get("!a:example"), Some(&(stamp, None)));
    }

    /// A4-5(b): A panic inside `token_saver` is observed by its supervisor, respawns with
    /// backoff, saves immediately on recovery, and continues saving subsequent refreshes.
    #[tokio::test]
    async fn token_saver_panic_triggers_supervised_restart_and_saves_tokens() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static FAST: [Duration; 3] = [
            Duration::from_millis(5),
            Duration::from_millis(5),
            Duration::from_millis(5),
        ];

        let (tx, _) = tokio::sync::broadcast::channel::<SessionChange>(8);
        let saves = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(AtomicUsize::new(0));

        let tx_spawn = tx.clone();
        let saves_spawn = Arc::clone(&saves);
        let attempts_spawn = Arc::clone(&attempts);
        let mut sup = crate::reply_guard::SupervisedTask::with_backoffs(
            "session::token_saver",
            &FAST,
            move |set, save_now| {
                let rx = tx_spawn.subscribe();
                let saves = Arc::clone(&saves_spawn);
                let attempts = Arc::clone(&attempts_spawn);
                set.spawn(keep_tokens_saved_with_initial(
                    rx,
                    save_now,
                    Unfenced::never(),
                    move || {
                        let saves = Arc::clone(&saves);
                        let attempts = Arc::clone(&attempts);
                        async move {
                            let n = attempts.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                panic!("synthetic token_saver panic");
                            }
                            saves.fetch_add(1, Ordering::SeqCst);
                            TokensSave::Saved
                        }
                    },
                    |_| {},
                    TOKENS_RETRY,
                ));
            },
        );

        // Trigger the first token refresh -> panics inside run #1.
        tx.send(SessionChange::TokensRefreshed).unwrap();
        // Step 1 observes panic and arms backoff.
        sup.step().await;
        assert_eq!(sup.restarts(), 1);
        assert_eq!(saves.load(Ordering::SeqCst), 0);

        // Step 2 sleeps the backoff and respawns with `save_now = true` (saving immediately).
        sup.step().await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while saves.load(Ordering::SeqCst) < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("respawned token_saver must save immediately on recovery");

        // A subsequent refresh is also saved by the respawned task.
        tx.send(SessionChange::TokensRefreshed).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while saves.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("respawned token_saver must handle subsequent refreshes");

        sup.shutdown().await;
    }

    /// A4-8: A stalled `sync.stop()` triggered by `MatrixCmd::NudgeSync` runs in a
    /// cancellable single-slot task so `MatrixCmd::Shutdown` finishes promptly and aborts
    /// the stalled stop; without `Shutdown`, `run_nudge_restart` times out `stop` and still
    /// runs `start`.
    #[tokio::test]
    async fn nudge_sync_stalled_stop_does_not_block_shutdown() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
        let stop_entered = Arc::new(tokio::sync::Notify::new());
        let stop_dropped = Arc::new(AtomicBool::new(false));

        let entered_c = Arc::clone(&stop_entered);
        let dropped_c = Arc::clone(&stop_dropped);
        let worker_loop = tokio::spawn(async move {
            let mut sync_ops = SyncOpRunner::default();
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    MatrixCmd::NudgeSync => {
                        let entered = Arc::clone(&entered_c);
                        let dropped = Arc::clone(&dropped_c);
                        sync_ops.enqueue(async move {
                            let stalled_stop = async move {
                                let _guard = crate::reply_guard::ReplyOnDrop::new(move || {
                                    dropped.store(true, Ordering::SeqCst);
                                });
                                entered.notify_one();
                                std::future::pending::<()>().await;
                            };
                            run_nudge_restart(
                                stalled_stop,
                                async {},
                                async {},
                                SYNC_STOP_TIMEOUT,
                                SYNC_START_TIMEOUT,
                            )
                            .await;
                        });
                    }
                    MatrixCmd::Shutdown => {
                        // As the worker at a session's end.
                        sync_ops.end().await;
                        break;
                    }
                    _ => {}
                }
            }
        });

        cmd_tx.send(MatrixCmd::NudgeSync).unwrap();
        tokio::time::timeout(Duration::from_secs(1), stop_entered.notified())
            .await
            .expect("stalled sync.stop should have started");

        // Shutdown must complete immediately even though sync.stop() is hung forever.
        let started = crate::time::Instant::now();
        cmd_tx.send(MatrixCmd::Shutdown).unwrap();
        tokio::time::timeout(Duration::from_secs(2), worker_loop)
            .await
            .expect("Shutdown must not block on stalled NudgeSync / sync.stop()")
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Shutdown took too long: {:?}",
            started.elapsed()
        );
        // Yield briefly for the aborted task to run its drop guard.
        tokio::time::timeout(Duration::from_secs(1), async {
            while !stop_dropped.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelling SyncOpRunner must abort the stalled sync.stop task");

        // Without Shutdown, run_nudge_restart bounds the stalled stop, waits for idle,
        // and proceeds to start.
        let waited_idle = Arc::new(AtomicBool::new(false));
        let started_sync = Arc::new(AtomicBool::new(false));
        let w = Arc::clone(&waited_idle);
        let s = Arc::clone(&started_sync);
        tokio::time::timeout(
            Duration::from_secs(1),
            run_nudge_restart(
                std::future::pending::<()>(),
                async move { w.store(true, Ordering::SeqCst) },
                async move { s.store(true, Ordering::SeqCst) },
                Duration::from_millis(20),
                Duration::from_millis(50),
            ),
        )
        .await
        .expect("run_nudge_restart must time out stalled stop");
        assert!(waited_idle.load(Ordering::SeqCst));
        assert!(started_sync.load(Ordering::SeqCst));

        // SyncOpRunner chains operations in FIFO order rather than aborting
        // an in-flight stop -> start when a second nudge arrives.
        let order = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let mut runner = SyncOpRunner::default();
        let o1 = Arc::clone(&order);
        let o2 = Arc::clone(&order);
        let done = Arc::new(tokio::sync::Notify::new());
        let done_c = Arc::clone(&done);
        runner.enqueue(async move {
            rt::sleep(Duration::from_millis(20)).await;
            o1.lock().unwrap().push(1);
        });
        runner.enqueue(async move {
            o2.lock().unwrap().push(2);
            done_c.notify_one();
        });
        tokio::time::timeout(Duration::from_secs(1), done.notified())
            .await
            .expect("second queued sync op must run after first completes");
        assert_eq!(*order.lock().unwrap(), vec![1, 2]);

        // unexpected Idle / Terminated schedules a start via Retry, and
        // observing Running clears it when not in an error streak.
        let mut retry = sync_retry::Retry::default();
        let t0 = crate::time::Instant::now();
        retry.schedule_start(t0, Duration::from_secs(1));
        assert_eq!(retry.next_due(), Some(t0 + Duration::from_secs(1)));
        assert!(retry.due(t0 + Duration::from_secs(1)).start);
        retry.schedule_start(t0, Duration::from_secs(1));
        retry.observed_running();
        assert_eq!(retry.next_due(), None);
    }

    /// `MatrixCmd::Logout` preempts the 5 s backoff immediately, AND
    /// user-intent commands (`Send`, `SendFiles`, `Recover`, `SaveFile`, `InThread(Send)`)
    /// arriving during backoff receive explicit failure events instead of being dropped.
    #[tokio::test]
    async fn error_backoff_handles_logout_and_refuses_queued_commands() {
        let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let mut search_history = false;
        tx.send(MatrixCmd::SearchHistory { enabled: true }).unwrap();
        tx.send(MatrixCmd::Send {
            room_id: "!a:x".to_owned(),
            message: crate::format::Outgoing::Text {
                plain: "hi".to_owned(),
                html: None,
                mentions: None,
            },
            reply_to: None,
            send: 3,
        })
        .unwrap();
        tx.send(MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 9,
            room_id: "!a:x".to_owned(),
            files: Vec::new(),
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        })
        .unwrap();
        tx.send(MatrixCmd::Recover {
            key: zeroize::Zeroizing::new("secret-key".to_owned()),
        })
        .unwrap();
        tx.send(MatrixCmd::Paginate {
            room_id: "!a:x".to_owned(),
            generation: 42,
        })
        .unwrap();
        tx.send(MatrixCmd::PaginateForwards {
            room_id: "!a:x".to_owned(),
            generation: 43,
        })
        .unwrap();
        tx.send(MatrixCmd::Logout).unwrap();

        let started = crate::time::Instant::now();
        let action = wait_session_error_retry(
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(action, ErrorRetryAction::Logout);
        assert!(search_history);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Logout must preempt the 5 s retry delay immediately"
        );

        let mut refused_send = false;
        let mut refused_files = false;
        let mut refused_recover = false;
        let mut refused_paginate = false;
        let mut refused_newer_page = false;
        while let Ok(ev) = events_rx.try_recv() {
            match ev {
                MatrixEvent::TextNotSent { send: 3, .. } => refused_send = true,
                MatrixEvent::FilesNotSent { send: 9, .. } => refused_files = true,
                MatrixEvent::RecoverResult(Err(_)) => refused_recover = true,
                MatrixEvent::PaginateFailed {
                    generation: 42,
                    newer: false,
                } => refused_paginate = true,
                MatrixEvent::PaginateFailed {
                    generation: 43,
                    newer: true,
                } => refused_newer_page = true,
                _ => {}
            }
        }
        assert!(
            refused_send,
            "Send during backoff must emit TextNotSent, so its text goes back"
        );
        assert!(
            refused_files,
            "SendFiles during backoff must emit FilesNotSent"
        );
        assert!(
            refused_recover,
            "Recover during backoff must emit RecoverResult(Err)"
        );
        assert!(
            refused_paginate,
            "Paginate during backoff must emit PaginateFailed"
        );
        assert!(
            refused_newer_page,
            "PaginateForwards during backoff is a failed page of newer messages, not the end"
        );
    }

    /// A nudge of the sync that comes while the session starts again (the window back in
    /// focus, a wake) is dropped without a word: the new session's sync starts anyway,
    /// and a toast about it would be noise.
    #[tokio::test]
    async fn a_nudge_while_the_session_starts_again_is_dropped_without_a_word() {
        let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let mut search_history = false;
        tx.send(MatrixCmd::NudgeSyncAfterFocus).unwrap();
        tx.send(MatrixCmd::NudgeSync).unwrap();
        tx.send(MatrixCmd::Logout).unwrap();
        let action = wait_session_error_retry(
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(action, ErrorRetryAction::Logout);
        assert!(
            events_rx.try_recv().is_err(),
            "a nudge during the restart is told nothing"
        );
    }

    #[test]
    fn stale_preview_stamp_and_invalidated_generation_are_dropped() {
        use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;

        let none = PreviewStamp::default();
        let at = |time: u32| PreviewStamp {
            latest: Some(MilliSecondsSinceUnixEpoch(time.into())),
            ..none
        };
        let (t1, t2) = (at(1_000), at(2_000));
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };

        // Fresh matching stamp populates `lines` and reports a visible change.
        previews.in_flight.insert("!r:localhost".into(), t1);
        assert!(previews.apply_done(
            PreviewDone {
                room_id: "!r:localhost".into(),
                stamp: t1,
                generation: previews.generation,
                line: Some("bob: first".into()),
            },
            Some(t1),
        ));
        assert_eq!(
            previews.lines.get("!r:localhost"),
            Some(&(t1, Some("bob: first".into())))
        );
        assert!(previews.in_flight.is_empty());

        // A room with no preview caches `(stamp, None)` without triggering a redraw.
        assert!(!previews.apply_done(
            PreviewDone {
                room_id: "!empty:localhost".into(),
                stamp: none,
                generation: previews.generation,
                line: None,
            },
            Some(none),
        ));
        assert_eq!(previews.lines.get("!empty:localhost"), Some(&(none, None)));

        // Stale stamp (`t1` finishing after room moved on to `t2`) is dropped and leaves
        // both the cached entry and the newer `in_flight` marker intact.
        previews.in_flight.insert("!r:localhost".into(), t2);
        assert!(!previews.apply_done(
            PreviewDone {
                room_id: "!r:localhost".into(),
                stamp: t1,
                generation: previews.generation,
                line: Some("bob: stale".into()),
            },
            Some(t2),
        ));
        assert_eq!(
            previews.lines.get("!r:localhost"),
            Some(&(t1, Some("bob: first".into())))
        );
        assert_eq!(previews.in_flight.get("!r:localhost"), Some(&t2));

        // Replacing a visible line with `None` (e.g. latest message redacted/ignored)
        // reports a visible change so the old line is cleared.
        assert!(previews.apply_done(
            PreviewDone {
                room_id: "!r:localhost".into(),
                stamp: t2,
                generation: previews.generation,
                line: None,
            },
            Some(t2),
        ));
        assert_eq!(previews.lines.get("!r:localhost"), Some(&(t2, None)));

        // Room vanished or left (`current_stamp == None`): result is dropped.
        assert!(!previews.apply_done(
            PreviewDone {
                room_id: "!gone:localhost".into(),
                stamp: t1,
                generation: previews.generation,
                line: Some("bob: gone".into()),
            },
            None,
        ));
        assert!(!previews.lines.contains_key("!gone:localhost"));

        // Invalidating (e.g. ignored list changed) bumps generation so an older
        // completion cannot write back into `lines`.
        let old_gen = previews.generation;
        previews.invalidate();
        assert!(previews.lines.is_empty());
        assert!(!previews.apply_done(
            PreviewDone {
                room_id: "!r:localhost".into(),
                stamp: t2,
                generation: old_gen,
                line: Some("ignored: spam".into()),
            },
            Some(t2),
        ));
        assert!(!previews.lines.contains_key("!r:localhost"));

        // Turning previews off drops completions cleanly.
        let active_gen = previews.generation;
        assert!(previews.set_enabled(false));
        assert!(!previews.apply_done(
            PreviewDone {
                room_id: "!r:localhost".into(),
                stamp: t2,
                generation: active_gen,
                line: Some("bob: late".into()),
            },
            Some(t2),
        ));
        assert!(!previews.lines.contains_key("!r:localhost"));
    }

    #[tokio::test]
    async fn preview_hydration_is_bounded_prioritizes_list_order_and_skips_left_rooms() {
        use matrix_sdk::ruma::room_id;

        let gone = room_id!("!gone:localhost");
        let client = left::testing::Server {
            joined: vec![
                gone.as_str(),
                "!p0:localhost",
                "!p1:localhost",
                "!p2:localhost",
                "!p3:localhost",
                "!p4:localhost",
                "!p5:localhost",
            ],
            ..left::testing::Server::default()
        }
        .client()
        .await;
        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = left::LeftRooms::default();
        left.mark(gone);
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let mut previews = Previews {
            enabled: true,
            ..Previews::default()
        };

        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert_eq!(previews.hydrating.len(), Previews::HYDRATE_AT_ONCE);
        assert!(!previews.in_flight.contains_key(gone.as_str()));
        let expected_top: Vec<String> = rooms
            .iter()
            .filter(|r| !left.gone(r))
            .take(Previews::HYDRATE_AT_ONCE)
            .map(|r| r.room_id().to_string())
            .collect();
        for id in &expected_top {
            assert!(
                previews.in_flight.contains_key(id),
                "expected top room {id} in first hydration batch"
            );
        }
    }

    #[test]
    fn event_by_timestamp_and_date_event_redact_debug() {
        let cmd = MatrixCmd::EventByTimestamp {
            request: 42,
            room_id: "!secret-room:example.org".into(),
            ts_ms: 1_735_689_600_000,
        };
        let cmd_dbg = format!("{cmd:?}");
        assert_eq!(cmd_dbg, "EventByTimestamp(request 42)");
        assert!(!cmd_dbg.contains("secret-room"), "{cmd_dbg}");
        assert!(!cmd_dbg.contains("1735689600000"), "{cmd_dbg}");
        let cmd_desc = cmd.describe();
        assert!(cmd_desc.contains("!secret-room:example.org"), "{cmd_desc}");
        assert!(!cmd_desc.contains("1735689600000"), "{cmd_desc}");

        let ok_ev = MatrixEvent::DateEvent {
            request: 42,
            room_id: "!secret-room:example.org".into(),
            result: Ok("$secret-event:example.org".into()),
        };
        let ok_dbg = format!("{ok_ev:?}");
        assert_eq!(ok_dbg, "DateEvent(request 42, ok: true)");
        assert!(!ok_dbg.contains("secret-room"), "{ok_dbg}");
        assert!(!ok_dbg.contains("secret-event"), "{ok_dbg}");
        let ok_desc = ok_ev.describe();
        assert!(ok_desc.contains("!secret-room:example.org"), "{ok_desc}");
        assert!(!ok_desc.contains("secret-event"), "{ok_desc}");

        let err_ev = MatrixEvent::DateEvent {
            request: 43,
            room_id: "!secret-room:example.org".into(),
            result: Err(DateJumpError::NotFound),
        };
        assert_eq!(format!("{err_ev:?}"), "DateEvent(request 43, ok: false)");
    }

    #[test]
    fn commands_and_events_print_no_ids_and_no_error_text() {
        let command = MatrixCmd::InThread {
            root: "$root:example.org".into(),
            command: Box::new(MatrixCmd::Typing {
                room_id: "!room:example.org".into(),
                typing: true,
            }),
        };
        assert_eq!(format!("{command:?}"), "InThread(Typing(true))");
        assert_eq!(
            command.describe(),
            "InThread($root:example.org, Typing(!room:example.org, true))"
        );
        // A message on its way, and its answers: the number only, never its text, the
        // room or what the server said.
        let command = MatrixCmd::Send {
            send: 3,
            room_id: "!room:example.org".into(),
            message: crate::format::Outgoing::Text {
                plain: "secret words".into(),
                html: None,
                mentions: None,
            },
            reply_to: Some("$event:example.org".into()),
        };
        assert_eq!(format!("{command:?}"), "Send");
        let event = MatrixEvent::TextQueued(3);
        assert_eq!(format!("{event:?}"), "TextQueued(send 3)");
        let event = MatrixEvent::TextNotSent {
            send: 3,
            reason: "Could not send: refused by example.org".into(),
        };
        assert_eq!(format!("{event:?}"), "TextNotSent(send 3)");
        assert_eq!(
            event.describe(),
            "TextNotSent(send 3, Could not send: refused by example.org)"
        );
        let command = MatrixCmd::Edit {
            send: 4,
            room_id: "!room:example.org".into(),
            item: crate::model::ItemRef::Event("$event:example.org".into()),
            message: crate::format::parse("secret words"),
        };
        assert_eq!(format!("{command:?}"), "Edit");
        let event = MatrixEvent::EditNotSent {
            send: 4,
            reason: "Could not edit: refused by example.org".into(),
        };
        assert_eq!(format!("{event:?}"), "EditNotSent(send 4)");
        let event = MatrixEvent::MessageWent {
            number: "a number".into(),
            event_id: "$event:example.org".into(),
        };
        assert_eq!(format!("{event:?}"), "MessageWent");
        let forward = DirectSend::Forward {
            from_room_id: "!room:example.org".into(),
            event_id: "$event:example.org".into(),
            to_room_id: "!other:example.org".into(),
        };
        let event = MatrixEvent::TryEnded {
            attempt: Attempt {
                send: forward,
                number: "a number".into(),
            },
            open: true,
        };
        assert_eq!(format!("{event:?}"), "TryEnded(Attempt(Forward), open)");
        let event =
            MatrixEvent::MessagesFound(vec![("a number".into(), "$event:example.org".into())]);
        assert_eq!(format!("{event:?}"), "MessagesFound(1 messages)");
        let event = MatrixEvent::DraftNotSaved {
            room_id: "!room:example.org".into(),
            thread: Some("$root:example.org".into()),
        };
        assert_eq!(format!("{event:?}"), "DraftNotSaved(in a thread)");
        let saved = MatrixEvent::DraftSaved {
            room_id: "!room:example.org".into(),
            thread: None,
        };
        assert_eq!(format!("{saved:?}"), "DraftSaved");
        assert_eq!(
            event.describe(),
            "DraftNotSaved(!room:example.org, $root:example.org)"
        );
        let saved = MatrixEvent::DraftSaved {
            room_id: "!room:example.org".into(),
            thread: Some("$root:example.org".into()),
        };
        assert_eq!(format!("{saved:?}"), "DraftSaved(in a thread)");
        assert_eq!(
            saved.describe(),
            "DraftSaved(!room:example.org, $root:example.org)"
        );
        // A timeline's messages: how many. A picture: nothing of what it is of, nor its
        // blurred preview.
        let picture = crate::model::ImageInfo {
            blurhash: crate::images::BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
            ..crate::images::testing::remote_image("mxc://example.org/cat", Some((4, 3)))
        };
        let debug = format!("{picture:?}");
        assert!(debug.contains("blurhash: true"), "{debug}");
        for private in ["LEHV", "example.org", "cat.png"] {
            assert!(!debug.contains(private), "{debug}");
        }
        // One that moves: neither its key nor where it is from.
        let job = crate::images::Job {
            id: 4_711,
            size: (4, 3),
            graphics: crate::images::testing::kitty_that_plays(),
        };
        let crate::model::ImageSource::Matrix(media) = picture.source.clone() else {
            panic!("a picture of a room");
        };
        let command = MatrixCmd::FetchAnimation {
            key: picture.key.clone(),
            media,
            size: Some(5),
            viewer: true,
            job,
        };
        assert_eq!(format!("{command:?}"), "FetchAnimation(viewer: true)");
        assert_eq!(command.describe(), "FetchAnimation(viewer: true)");
        let event = MatrixEvent::Animation {
            key: picture.key.clone(),
            viewer: true,
            job,
            result: Err(crate::images::Refused::TooMuch),
        };
        assert_eq!(format!("{event:?}"), "Animation(Err(TooMuch))");
        let event = MatrixEvent::Timeline {
            room_id: "!room:example.org".into(),
            generation: 2,
            messages: vec![crate::model::Message {
                image: Some(picture),
                ..Default::default()
            }],
            reached_start: false,
            detached: None,
        };
        for told in [format!("{event:?}"), event.describe()] {
            assert!(told.contains("1 messages"), "{told}");
            assert!(!told.contains("LEHV"), "{told}");
        }
        // Files stopped part-way: how far, never the reason (it may name a file).
        let event = MatrixEvent::FilesPartlySent {
            send: 3,
            from: 1,
            reason: "notes.txt: stopped".into(),
        };
        assert_eq!(format!("{event:?}"), "FilesPartlySent(from 1)");
        for event in [
            MatrixEvent::EditQueued(3),
            MatrixEvent::EditUnsure(3),
            MatrixEvent::AloneUnsure("your vote"),
        ] {
            let told = format!("{event:?}");
            let plain = [
                "EditQueued(send 3)",
                "EditUnsure(send 3)",
                "AloneUnsure(your vote)",
            ];
            assert!(plain.contains(&told.as_str()), "{told}");
        }
        let event = MatrixEvent::FilesUnsure { send: 3, from: 1 };
        assert_eq!(format!("{event:?}"), "FilesUnsure(from 1)");
        let event = MatrixEvent::SendsWait {
            room_id: "!secret:example.org".to_owned(),
            waiting: Some(Waiting {
                messages: vec![(None, 2), (Some("$secret".to_owned()), 1)],
                first: Some("$secret".to_owned()),
                step: LaneStep::Reading("secret.jpg".to_owned()),
            }),
        };
        let shown = format!("{event:?}");
        assert!(shown.contains("3 for Reading"), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
        // One file of a send: which place, and whether it goes, never its name.
        for (result, told) in [
            (Ok(()), "ok: true"),
            (Err("notes.txt is gone".to_owned()), "ok: false"),
        ] {
            let event = MatrixEvent::FileOfSend {
                send: 3,
                at: 1,
                result,
            };
            for said in [format!("{event:?}"), event.describe()] {
                assert_eq!(said, format!("FileOfSend(file 1, {told})"));
            }
        }
        for (taken, told) in [(true, "ok: true"), (false, "ok: false")] {
            let event = MatrixEvent::FileTakenOut {
                send: 3,
                at: 1,
                taken,
            };
            for said in [format!("{event:?}"), event.describe()] {
                assert_eq!(said, format!("FileTakenOut(file 1, {told})"));
            }
        }
        // Big uploads cut off: how many, never the room or the name.
        let event = MatrixEvent::BigUploadsInterrupted {
            uploads: vec![Interrupted {
                room_id: "!room:example.org".into(),
                name: "secret plans.mp4".into(),
                size: 5,
                waiting: false,
                maybe_sent: false,
            }],
            more: 2,
        };
        assert_eq!(format!("{event:?}"), "BigUploadsInterrupted(3 uploads)");
        let event = MatrixEvent::Waited(Waited {
            rooms: vec![("!room:example.org".into(), 2)],
            gone: 1,
            ..Waited::default()
        });
        assert_eq!(format!("{event:?}"), "Waited");
        assert_eq!(event.describe(), "Waited");
        assert_eq!(format!("{:?}", MatrixCmd::WaitedTold), "WaitedTold");
        let last = LastDraft {
            room_id: "!room:example.org".into(),
            thread: Some("$root".into()),
            text: "secret plans".into(),
            below_stored: true,
        };
        assert_eq!(
            format!("{last:?}"),
            "LastDraft { in_thread: true, bytes: 12, below_stored: true, .. }"
        );
        let command = MatrixCmd::KeepDrafts {
            user_id: "@alice:example.org".into(),
            drafts: vec![last],
        };
        assert_eq!(format!("{command:?}"), "KeepDrafts(1 drafts)");
        let event = MatrixEvent::Queued {
            request: Some(7),
            queued: Queued::Something(4711),
            drafts: vec![("!room:example.org".into(), Some("$root".into()))],
        };
        assert_eq!(format!("{event:?}"), "Queued(Something)");
        assert_eq!(event.describe(), "Queued(Something)");
        assert_eq!(
            format!("{:?}", MatrixCmd::AskQueued { request: 7 }),
            "AskQueued"
        );
        let place = ("!room:example.org".into(), Some("$root".into()));
        for places in [None, Some(vec![place])] {
            let event = MatrixEvent::DraftsCameBack {
                places,
                note: Some(1),
            };
            assert_eq!(format!("{event:?}"), "DraftsCameBack");
            assert_eq!(event.describe(), "DraftsCameBack");
        }
        let event = MatrixEvent::DraftsKept {
            user_id: "@alice:example.org".into(),
            places: vec![("!room:example.org".into(), Some("$root".into()))],
        };
        assert_eq!(format!("{event:?}"), "DraftsKept(1 places)");
        assert_eq!(event.describe(), "DraftsKept(1 places)");
        let bridges_ev = MatrixEvent::RoomBridges {
            room_id: "!room:example.org".into(),
            networks: vec!["Signal".into()],
        };
        assert_eq!(format!("{bridges_ev:?}"), "RoomBridges(1 bridges)");
        assert_eq!(
            bridges_ev.describe(),
            "RoomBridges(!room:example.org, 1 bridges)"
        );
        let command = MatrixCmd::Manage(ManageCmd::Leave {
            room_id: "!room:example.org".into(),
        });
        assert_eq!(format!("{command:?}"), "Manage(Leave)");
        // Replaced rooms: the way to the new room and the upgrade name no room, and a
        // room list says nothing of what its rooms continue in or continue.
        let command = MatrixCmd::Manage(ManageCmd::FollowTombstone {
            request: 1,
            room_id: "!room:example.org".into(),
        });
        assert_eq!(format!("{command:?}"), "Manage(FollowTombstone(request 1))");
        let command = MatrixCmd::Manage(ManageCmd::Upgrade {
            request: 2,
            room_id: "!room:example.org".into(),
        });
        assert_eq!(format!("{command:?}"), "Manage(Upgrade(request 2))");
        // Who gets into a room: which rule, and how many spaces; no room, no space, and
        // nothing of what the server said about it.
        let command = MatrixCmd::Manage(ManageCmd::SetJoinRule {
            room_id: "!room:example.org".into(),
            rule: RoomJoinRule::Restricted,
            add: vec!["!space:example.org".into(), "!other:example.org".into()],
            remove: vec!["!old:example.org".into()],
        });
        assert_eq!(
            format!("{command:?}"),
            "Manage(SetJoinRule(Restricted, add: 2, remove: 1))"
        );
        let command = MatrixCmd::Manage(ManageCmd::SetGuestAccess {
            room_id: "!room:example.org".into(),
            access: RoomGuestAccess::CanJoin,
        });
        assert_eq!(format!("{command:?}"), "Manage(SetGuestAccess(CanJoin))");
        let command = MatrixCmd::Manage(ManageCmd::SetListed {
            room_id: "!room:example.org".into(),
            listed: true,
        });
        assert_eq!(format!("{command:?}"), "Manage(SetListed(true))");
        let command = MatrixCmd::Manage(ManageCmd::Access {
            request: 6,
            room_id: "!room:example.org".into(),
        });
        assert_eq!(format!("{command:?}"), "Manage(Access(request 6))");
        let event = MatrixEvent::Manage(ManageEvent::Access {
            request: 6,
            room_id: "!room:example.org".into(),
            listed: Err("refused by example.org".into()),
            guests: Ok(RoomGuestAccess::Forbidden),
        });
        assert_eq!(
            format!("{event:?}"),
            "Manage(Access(request 6, listed ok: false, guests ok: true))"
        );
        let event = MatrixEvent::Manage(ManageEvent::StepDone {
            request: 7,
            room_id: "!room:example.org".into(),
            change: Change::Ban,
            result: Err("refused by example.org".into()),
        });
        assert_eq!(
            format!("{event:?}"),
            "Manage(StepDone(request 7, Ban, ok: false))"
        );
        // Push while the browser app is closed: no key, no address, no server's words.
        let command = MatrixCmd::Push(PushCmd::Unregister {
            request: 3,
            pushkey: Some("BPrivateKeyOfTheBrowser".into()),
        });
        assert_eq!(
            format!("{command:?}"),
            "Push(Unregister(request 3, key given: true))"
        );
        let event = MatrixEvent::Push(PushEvent::Registered {
            request: 4,
            result: Err("refused by example.org".into()),
        });
        assert_eq!(
            format!("{event:?}"),
            "Push(Registered(request 4, ok: false))"
        );
        let event = MatrixEvent::Push(PushEvent::Offer {
            request: 5,
            offer: crate::push::Offer::Unusable,
        });
        assert_eq!(format!("{event:?}"), "Push(Offer(request 5, unusable))");
        let rooms = MatrixEvent::Rooms(vec![RoomSummary {
            id: "!room:example.org".into(),
            name: "Secret Garden".into(),
            category: RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: crate::replaced::Lineage {
                tombstoned: true,
                successor: Some("!successor:secret.example".into()),
                reason: Some("secret reason".into()),
                predecessor: Some("!predecessor:secret.example".into()),
                predecessor_via: vec!["secret.example".into()],
            },
        }]);
        for text in [format!("{rooms:?}"), rooms.describe()] {
            assert!(!text.contains("secret"), "{text}");
            assert!(!text.contains("Secret"), "{text}");
            assert!(!text.contains("example.org"), "{text}");
        }
        assert_eq!(format!("{:?}", MatrixCmd::NudgeSync), "NudgeSync");
        assert_eq!(MatrixCmd::NudgeSync.describe(), "NudgeSync");
        assert_eq!(format!("{:?}", MatrixCmd::PauseSync), "PauseSync");
        assert_eq!(MatrixCmd::PauseSync.describe(), "PauseSync");
        assert_eq!(format!("{:?}", MatrixCmd::ResumeSync), "ResumeSync");
        assert_eq!(MatrixCmd::ResumeSync.describe(), "ResumeSync");
        assert_eq!(format!("{:?}", MatrixCmd::Abandon), "Abandon");
        assert_eq!(MatrixCmd::Abandon.describe(), "Abandon");
        assert_eq!(
            format!("{:?}", MatrixCmd::NudgeSyncAfterFocus),
            "NudgeSyncAfterFocus"
        );
        assert_eq!(MatrixCmd::NetworkGone.describe(), "NetworkGone");
        assert_eq!(
            MatrixCmd::NudgeSyncAfterFocus.describe(),
            "NudgeSyncAfterFocus"
        );
        // Files: how many, and how many of them are voice messages. No path, no
        // caption, and nothing of the sound.
        let mut command = MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 7,
            room_id: "!room:example.org".into(),
            files: vec![
                std::path::PathBuf::from("/home/someone/secret-plan.pdf").into(),
                std::path::PathBuf::from("/run/user/1000/default-audio/voice-0123456789abcdef.ogg")
                    .into(),
            ],
            caption: Some(crate::format::parse("the secret plan for example.org")),
            reply_to: Some("$event:example.org".into()),
            noted: Vec::new(),
        };
        assert_eq!(format!("{command:?}"), "SendFiles(2 files)");
        assert_eq!(command.describe(), "SendFiles(!room:example.org, 2 files)");
        if let MatrixCmd::SendFiles { files, .. } = &mut command {
            files[1].voice = Some(VoiceMeta {
                duration: Duration::from_millis(12_345),
                waveform: vec![77; 5],
            });
            // Nor does a file on its own say where it is.
            assert_eq!(format!("{files:?}"), "[OutgoingFile, OutgoingFile(voice)]");
        }
        assert_eq!(format!("{command:?}"), "SendFiles(2 files, 1 voice)");
        assert_eq!(
            command.describe(),
            "SendFiles(!room:example.org, 2 files, 1 voice)"
        );
        // From memory (the browser): a length, no name, no content.
        let secret = crate::files::Source::Bytes {
            name: "secret-plan.pdf".into(),
            mime: "application/pdf".into(),
            data: b"the secret plan".to_vec().into(),
            video: None,
            small: None,
        };
        let command = MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 8,
            room_id: "!room:example.org".into(),
            files: vec![secret.clone().into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        };
        assert_eq!(format!("{command:?}"), "SendFiles(1 files)");
        if let MatrixCmd::SendFiles { files, .. } = &command {
            assert_eq!(format!("{files:?}"), "[OutgoingFile(15 bytes)]");
        }
        let command = MatrixCmd::SetOwnAvatar {
            metadata: Metadata::Keep,
            source: secret,
        };
        assert_eq!(format!("{command:?}"), "SetOwnAvatar(Bytes(15 bytes))");
        let command = MatrixCmd::SetOwnAvatar {
            metadata: Metadata::Keep,
            source: std::path::PathBuf::from("/home/someone/secret-face.png").into(),
        };
        assert_eq!(format!("{command:?}"), "SetOwnAvatar(Path)");
        // A big file the page holds: its numbers and its size; no room, no name, no
        // caption, no message replied to, and no reason it failed for.
        let film = crate::files::PickedFile::from_bytes("secret-film.mp4", "video/mp4", vec![0; 9]);
        let command = MatrixCmd::BigUpload(BigUploadCmd::Start {
            metadata: Metadata::Keep,
            upload: 4,
            attempt: 2,
            room_id: "!room:example.org".into(),
            file: film.clone(),
            caption: Some(crate::format::parse("the secret plan for example.org")),
            reply_to: Some("$event:example.org".into()),
        });
        let start = "Start(upload 4, attempt 2, 9 bytes, caption: true, reply: true)";
        assert_eq!(format!("{command:?}"), format!("BigUpload({start})"));
        assert_eq!(
            command.describe(),
            format!("BigUpload(!room:example.org, {start})")
        );
        let command = MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 4 });
        assert_eq!(format!("{command:?}"), "BigUpload(Cancel(upload 4))");
        let command = MatrixCmd::BigUpload(BigUploadCmd::Waiting {
            room_id: "!room:example.org".into(),
            files: vec![WaitingFile {
                upload: 5,
                name: "secret-film.mp4".into(),
                size: 9,
            }],
        });
        assert_eq!(format!("{command:?}"), "BigUpload(Waiting(1 files))");
        assert_eq!(
            command.describe(),
            "BigUpload(!room:example.org, Waiting(1 files))"
        );
        let command = MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads: vec![5] });
        assert_eq!(format!("{command:?}"), "BigUpload(Forget(1 files))");
        let command = MatrixCmd::BigUpload(BigUploadCmd::Told);
        assert_eq!(format!("{command:?}"), "BigUpload(Told)");
        let command = MatrixCmd::BigUpload(BigUploadCmd::Keep {
            uploads: vec![1, 2],
        });
        assert_eq!(format!("{command:?}"), "BigUpload(Keep(2 files))");
        let command = MatrixCmd::SetOwnAvatar {
            metadata: Metadata::Keep,
            source: crate::files::Source::Picked(film),
        };
        assert_eq!(format!("{command:?}"), "SetOwnAvatar(Picked(9 bytes))");
        let event = MatrixEvent::BigUpload(BigUploadUpdate {
            upload: 4,
            attempt: 2,
            state: BigUploadState::Failed("the server said: 500 private.example.org".into()),
        });
        let shown = format!("{event:?} {}", event.describe());
        assert!(!shown.contains("private"), "{shown}");
        assert!(
            shown.contains("upload: 4, attempt: 2, state: Failed"),
            "{shown}"
        );
        // The answer to a cancel: only whether the file went.
        let event = MatrixEvent::BigUpload(BigUploadUpdate {
            upload: 4,
            attempt: 2,
            state: BigUploadState::Cancelled { sent: true },
        });
        let shown = format!("{event:?} {}", event.describe());
        assert!(
            shown.contains("upload: 4, attempt: 2, state: Cancelled(sent: true)"),
            "{shown}"
        );
        // Browser avatar bytes: length, mime, and dimensions only — never URL or raw bytes.
        let event = MatrixEvent::AvatarBytes {
            url: "mxc://private.example.org/secret-avatar".into(),
            bytes: b"SECRET_AVATAR_PAYLOAD".to_vec(),
            mime: "image/jpeg",
            original: (96, 96),
        };
        let shown = format!("{event:?} {}", event.describe());
        assert!(shown.contains("AvatarBytes"), "{shown}");
        assert!(shown.contains("bytes_len: 21"), "{shown}");
        assert!(shown.contains("image/jpeg"), "{shown}");
        assert!(shown.contains("96x96"), "{shown}");
        assert!(!shown.contains("private"), "{shown}");
        assert!(!shown.contains("secret-avatar"), "{shown}");
        assert!(!shown.contains("SECRET_AVATAR"), "{shown}");
        // Browser emote bytes: length, mime, and dimensions only — never URL or raw bytes.
        let event = MatrixEvent::EmoteBytes {
            url: "mxc://private.example.org/secret-emote".into(),
            bytes: b"SECRET_EMOTE_PAYLOAD".to_vec(),
            mime: "image/png",
            original: (64, 64),
        };
        let shown = format!("{event:?} {}", event.describe());
        assert!(shown.contains("EmoteBytes"), "{shown}");
        assert!(shown.contains("bytes_len: 20"), "{shown}");
        assert!(shown.contains("image/png"), "{shown}");
        assert!(shown.contains("64x64"), "{shown}");
        assert!(!shown.contains("private"), "{shown}");
        assert!(!shown.contains("secret-emote"), "{shown}");
        assert!(!shown.contains("SECRET_EMOTE"), "{shown}");
        // A sound to transcribe: its number, and no reason as anything worded it.
        let event = MatrixEvent::SpeechFetched {
            id: 3,
            result: Err("the download from private.example.org failed".into()),
        };
        let shown = format!("{event:?} {}", event.describe());
        assert!(shown.contains("SpeechFetched(run 3"), "{shown}");
        assert!(!shown.contains("private"), "{shown}");
        assert_eq!(
            format!("{:?}", MatrixCmd::CancelSpeech { id: 3 }),
            "CancelSpeech(run 3)"
        );
        // Saved messages: neither which, nor what was found about them.
        let command = MatrixCmd::Saved(SavedCmd::Fetch {
            request: 3,
            items: vec![("!room:example.org".into(), "$event:example.org".into())],
        });
        assert_eq!(format!("{command:?}"), "Saved(Fetch(request 3, 1 items))");
        assert_eq!(command.describe(), "Saved(Fetch(request 3, 1 items))");
        let event = MatrixEvent::Saved(SavedEvent::Details {
            request: 3,
            items: vec![crate::saved::SavedDetails {
                room_id: "!room:example.org".into(),
                event_id: "$event:example.org".into(),
                sender: "Alice of example.org".into(),
                sender_id: Some("@alice:example.org".into()),
                snippet: "the secret plan for example.org".into(),
                text: crate::saved::SavedText::Text,
            }],
        });
        assert_eq!(format!("{event:?}"), "Saved(Details(request 3, 1 items))");
        let click = MatrixEvent::NoticeClicked {
            room_id: "!room:example.org".into(),
            event: Some((
                "$event:example.org".into(),
                Some("$root:example.org".into()),
            )),
        };
        assert_eq!(format!("{click:?}"), "NoticeClicked");
        let late = MatrixEvent::LateNotice(Notice {
            room_id: "!room:example.org".into(),
            room: "Plans of example.org".into(),
            sender: "Alice of example.org".into(),
            body: "the secret plan for example.org".into(),
            highlight: true,
            thread: Some("$root:example.org".into()),
        });
        assert_eq!(format!("{late:?}"), "LateNotice(highlight: true)");
        assert_eq!(late.describe(), "LateNotice(highlight: true)");
        // What `serve` asks for and is told: no room, no text, no event, no reason, and
        // nothing of the key with which a client may repeat it.
        let key = || crate::agent::retry::RetryKey::parse("key", "secret-plan").ok();
        let command = MatrixCmd::Agent(AgentCmd::Send {
            request: 4,
            room_id: "!room:example.org".into(),
            text: "the secret plan for example.org".into(),
            key: key(),
        });
        assert_eq!(format!("{command:?}"), "Agent(Send(request 4))");
        assert_eq!(
            command.describe(),
            "Agent(Send(request 4, !room:example.org))"
        );
        let command = MatrixCmd::Agent(AgentCmd::Watch {
            room_id: "!room:example.org".into(),
        });
        assert_eq!(format!("{command:?}"), "Agent(Watch)");
        let command = MatrixCmd::Agent(AgentCmd::Edit {
            request: 5,
            room_id: "!room:example.org".into(),
            event_id: "$event:example.org".into(),
            signature: "[builder of example.org] ".into(),
            text: "[builder of example.org] the secret plan".into(),
            key: key(),
        });
        assert_eq!(format!("{command:?}"), "Agent(Edit(request 5))");
        let place = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let command = MatrixCmd::Agent(AgentCmd::Upload {
            request: 6,
            room_id: "!room:example.org".into(),
            file: Box::new(FileToSend {
                name: "secret-plan.pdf".into(),
                bytes: b"the secret plan".to_vec(),
                signature: Some("[builder of example.org] ".into()),
                caption: Some("[builder of example.org] the secret plan".into()),
                reply_to: Some("$event:example.org".into()),
                key: key(),
                place: place.try_acquire_owned().unwrap(),
            }),
        });
        assert_eq!(format!("{command:?}"), "Agent(Upload(request 6, 15 bytes))");
        assert_eq!(
            command.describe(),
            "Agent(Upload(request 6, !room:example.org, 15 bytes))"
        );
        // Collecting a room's text: no room, no event, no name, no folder.
        let command = MatrixCmd::Collect(CollectCmd::Archive {
            request: 6,
            room_id: "!room:example.org".into(),
            span: crate::collect::Span::Days(7),
            to: crate::files::SaveTo::Dir("/home/alice/secret-folder".into()),
            room_name: "Plans of example.org".into(),
            file_name: "Plans-of-example.org-2026-11-29.md".into(),
        });
        assert_eq!(
            format!("{command:?}"),
            "Collect(Archive(request 6, Days(7)))"
        );
        assert_eq!(
            command.describe(),
            "Collect(Archive(request 6, !room:example.org, Days(7)))"
        );
        let download_archive = MatrixCmd::Collect(CollectCmd::Archive {
            request: 6,
            room_id: "!room:example.org".into(),
            span: crate::collect::Span::Days(7),
            to: crate::files::SaveTo::Download,
            room_name: "Plans of example.org".into(),
            file_name: "Plans-of-example.org-2026-11-29-1405.md".into(),
        });
        assert_eq!(
            format!("{download_archive:?}"),
            "Collect(Archive(request 6, Days(7)))"
        );
        let attachment = crate::model::Attachment {
            key: "mxc://example.org/secret-media".into(),
            name: "secret-plan.pdf".into(),
            size: Some(42),
            kind: crate::model::MediaKind::File,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                matrix_sdk::ruma::OwnedMxcUri::from("mxc://example.org/secret-media"),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        };
        let save_dir = MatrixCmd::SaveFile {
            file: attachment.clone(),
            to: crate::files::SaveTo::Dir("/home/alice/secret-folder".into()),
            open: false,
            max_bytes: None,
        };
        assert_eq!(format!("{save_dir:?}"), "SaveFile(Dir, open: false)");
        let save_download = MatrixCmd::SaveFile {
            file: attachment.clone(),
            to: crate::files::SaveTo::Download,
            open: true,
            max_bytes: Some(crate::files::DESKTOP_DOWNLOAD_LIMIT),
        };
        assert_eq!(
            format!("{save_download:?}"),
            "SaveFile(Download, open: true)"
        );
        let fetch_video = MatrixCmd::FetchVideo {
            id: 9,
            file: crate::model::Attachment {
                mime: Some("video/x-secret-vendor".into()),
                ..attachment
            },
            max_bytes: 100_000_000,
        };
        let fetch_video_dbg = format!("{fetch_video:?}");
        assert_eq!(fetch_video_dbg, "FetchVideo(video 9, max 100000000)");
        assert_eq!(format!("{:?}", MatrixCmd::CancelVideo), "CancelVideo");
        let video_fetched = MatrixEvent::VideoFetched {
            id: 9,
            result: Ok(b"classified-video".to_vec().into()),
        };
        assert_eq!(
            format!("{video_fetched:?}"),
            "VideoFetched(video 9, ok: true)"
        );
        let held = crate::files::Content::Held(crate::files::HeldDownload::new(Checked::of(
            b"classified-video",
        )));
        assert_eq!(format!("{held:?}"), "Held(16 bytes)");
        let video_held = MatrixEvent::VideoFetched {
            id: 9,
            result: Ok(held),
        };
        assert_eq!(format!("{video_held:?}"), "VideoFetched(video 9, ok: true)");
        let video_err = MatrixEvent::VideoFetched {
            id: 9,
            result: Err(crate::video::FetchError::TooLarge),
        };
        assert_eq!(format!("{video_err:?}"), "VideoFetched(video 9, ok: false)");
        let saved_bytes_event = MatrixEvent::FileSaved {
            key: "mxc://example.org/secret-media".into(),
            open: true,
            result: Ok(crate::files::Saved::Bytes {
                name: "secret-plan.pdf".into(),
                mime: "application/pdf".into(),
                data: b"classified".to_vec().into(),
            }),
        };
        assert_eq!(format!("{saved_bytes_event:?}"), "FileSaved(ok: true)");
        let command = MatrixCmd::Collect(CollectCmd::Unread {
            request: 7,
            room_id: "!room:example.org".into(),
            from: Some("$event:example.org".into()),
            newest: 50,
        });
        assert_eq!(
            format!("{command:?}"),
            "Collect(Unread(request 7, from: true))"
        );
        let command = MatrixCmd::Collect(CollectCmd::Last {
            request: 8,
            room_id: "!room:example.org".into(),
            count: 50,
        });
        assert_eq!(
            format!("{command:?}"),
            "Collect(Last(request 8, 50 messages))"
        );
        assert_eq!(
            command.describe(),
            "Collect(Last(request 8, !room:example.org, 50 messages))"
        );
        // The gallery's walk: no room, no place in the history, no file names.
        let command = MatrixCmd::Collect(CollectCmd::Gallery {
            request: 9,
            room_id: "!room:example.org".into(),
            from: Some("s72_secret_place".into()),
            most: 5_000,
            memory: Some(WalkMemory::default()),
        });
        assert_eq!(
            format!("{command:?}"),
            "Collect(Gallery(request 9, from: true, 5000 events, memory: true))"
        );
        assert_eq!(
            command.describe(),
            "Collect(Gallery(request 9, !room:example.org, from: true, 5000 events, memory: true))"
        );
        for (event, shown) in [
            (
                CollectEvent::Gallery {
                    request: 9,
                    found: vec![crate::gallery::Item {
                        id: "$event:example.org".into(),
                        kind: crate::gallery::Kind::File,
                        name: "secret-plans.pdf".into(),
                        size: Some(12),
                        sender: "Alice of example.org".into(),
                        sent_at: Some(1),
                        time: "12:00".into(),
                        date: Some(jiff::civil::date(2026, 12, 8)),
                        day: String::new(),
                        image: None,
                        file: None,
                    }],
                    gone: vec!["$gone:example.org".into()],
                    looked: 100,
                },
                "Collect(Gallery(request 9, 1 found, 1 gone, 100 looked at))",
            ),
            (
                CollectEvent::GalleryDone {
                    request: 9,
                    end: GalleryEnd {
                        cut: Some(crate::collect::Cut::Limit),
                        from: Some("s72_secret_place".into()),
                    },
                    memory: Some(WalkMemory::default()),
                },
                "Collect(GalleryDone(request 9, GalleryEnd { cut: Some(Limit), from: true }, memory: true))",
            ),
            (
                CollectEvent::Progress {
                    request: 6,
                    loaded: 200,
                },
                "Collect(Progress(request 6, 200 loaded))",
            ),
            (
                CollectEvent::Unread {
                    request: 7,
                    result: Ok(UnreadText {
                        text: "the secret plan for example.org".into(),
                        messages: 1,
                        cut: false,
                        known: true,
                        stopped: None,
                    }),
                },
                "Collect(Unread(request 7, 1 messages))",
            ),
            (
                CollectEvent::Archived {
                    request: 6,
                    result: Ok(Archived {
                        saved: crate::files::Saved::Path(
                            "/home/alice/secret-folder/Plans.md".into(),
                        ),
                        messages: 3,
                        cut: None,
                    }),
                },
                "Collect(Archived(request 6, 3 messages))",
            ),
            (
                CollectEvent::Archived {
                    request: 6,
                    result: Ok(Archived {
                        saved: crate::files::Saved::Bytes {
                            name: "Plans-of-example.md".into(),
                            mime: "text/markdown".into(),
                            data: b"# Plans of example.org".to_vec().into(),
                        },
                        messages: 3,
                        cut: None,
                    }),
                },
                "Collect(Archived(request 6, 3 messages))",
            ),
            (
                CollectEvent::Archived {
                    request: 6,
                    result: Err("could not write /home/alice/secret-folder".into()),
                },
                "Collect(Archived(request 6, ok: false))",
            ),
        ] {
            assert_eq!(format!("{:?}", MatrixEvent::Collect(event)), shown);
        }
        let told = crate::agent::proto::Msg {
            event_id: "$event:example.org".into(),
            sender: "@alice:example.org".into(),
            sender_name: "Alice of example.org".into(),
            timestamp_ms: 1,
            kind: "text".into(),
            body: "the secret plan for example.org".into(),
            edited: false,
            own: false,
            truncated: false,
            hidden_characters: false,
            warning: None,
            verified: true,
            untrusted: None,
            reply_to: Some("$secret:example.org".into()),
            media: Some(crate::agent::proto::MediaHint {
                kind: "file".into(),
                bytes: Some(7),
                mime: Some("example.org/secret".into()),
            }),
            reactions: vec![crate::agent::proto::Reaction {
                key: "example.org".into(),
                count: 1,
            }],
        };
        let found = told.clone();
        for (event, shown) in [
            (
                AgentEvent::Sent {
                    request: 4,
                    result: Ok("$event:example.org".into()),
                },
                "Agent(Sent(request 4, ok: true))",
            ),
            (
                AgentEvent::Sent {
                    request: 4,
                    result: Err("#secret:example.org refused it".into()),
                },
                "Agent(Sent(request 4, ok: false))",
            ),
            (
                AgentEvent::Read {
                    request: 5,
                    result: Ok(vec![told.clone()].into()),
                },
                "Agent(Read(request 5, 1 messages))",
            ),
            (
                AgentEvent::Watched {
                    room_id: "!room:example.org".into(),
                    messages: vec![told.clone(), told],
                },
                "Agent(Watched(2 messages))",
            ),
            (
                AgentEvent::WatchEnded {
                    room_id: "!room:example.org".into(),
                    reason: "not in #secret:example.org".into(),
                },
                "Agent(WatchEnded)",
            ),
            (
                AgentEvent::Found {
                    request: 6,
                    result: Ok(Box::new(Found {
                        message: found,
                        name: Some("plan of example.org.pdf".into()),
                        file: Ok(HeldFile::for_test("secret")),
                    })),
                },
                "Agent(Found(request 6, ok: true))",
            ),
            (
                AgentEvent::Fetched {
                    request: 7,
                    result: Ok(b"example.org".to_vec()),
                },
                "Agent(Fetched(request 7, 11 bytes))",
            ),
        ] {
            assert_eq!(format!("{:?}", MatrixEvent::Agent(event)), shown);
        }
        let event = MatrixEvent::Agent(AgentEvent::WatchEnded {
            room_id: "!room:example.org".into(),
            reason: "gone".into(),
        });
        assert_eq!(
            event.describe(),
            "Agent(WatchEnded(!room:example.org, gone))"
        );
        let event = MatrixEvent::Timeline {
            room_id: "!room:example.org".into(),
            generation: 3,
            messages: Vec::new(),
            reached_start: true,
            detached: None,
        };
        assert_eq!(
            format!("{event:?}"),
            "Timeline(generation 3, 0 messages, start: true, detached: false)"
        );
        let failed = "Could not join #secret:example.org: not allowed";
        for event in [
            MatrixEvent::ActionFailed(failed.into()),
            MatrixEvent::Error(failed.into()),
            MatrixEvent::LoginFailed(failed.into()),
            MatrixEvent::Sync(SyncStatus::Error(failed.into())),
            MatrixEvent::LoggedIn {
                user_id: "@alice:example.org".into(),
            },
            MatrixEvent::Blocked {
                hold: Hold::Unreadable,
                reason: failed.into(),
            },
        ] {
            let text = format!("{event:?}");
            assert!(!text.contains("example.org"), "{text}");
        }
        let blocked = MatrixEvent::Blocked {
            hold: Hold::Keyring,
            reason: failed.into(),
        };
        assert_eq!(format!("{blocked:?}"), "Blocked(Keyring)");
        assert_eq!(format!("{:?}", MatrixCmd::RetryRestore), "RetryRestore");
        assert_eq!(
            MatrixEvent::ActionFailed(failed.into()).describe(),
            format!("ActionFailed({failed})")
        );
        let packs = |room_id: Option<&str>| MatrixEvent::EmotePacks {
            room_id: room_id.map(str::to_owned),
            catalog: EmoteCatalog::default(),
        };
        let event = packs(Some("!room:example.org"));
        assert_eq!(
            format!("{event:?}"),
            "EmotePacks(EmoteCatalog { packs: 0 })"
        );
        assert_eq!(
            event.describe(),
            "EmotePacks(!room:example.org, EmoteCatalog { packs: 0 })"
        );
        assert_eq!(
            format!("{:?}", packs(None)),
            "EmotePacks(no room, EmoteCatalog { packs: 0 })"
        );
        let cmd = MatrixCmd::SetImagePackEnabledGlobally {
            room_id: "!packroom:example.org".into(),
            state_key: "secret_state_key".into(),
            enabled: true,
        };
        let cmd_dbg = format!("{cmd:?}");
        assert_eq!(cmd_dbg, "SetImagePackEnabledGlobally(true)");
        assert!(!cmd_dbg.contains("packroom"), "{cmd_dbg}");
        assert!(!cmd_dbg.contains("secret_state_key"), "{cmd_dbg}");
        assert!(cmd.describe().contains("!packroom:example.org"));

        let res = MatrixEvent::ImagePackGlobalResult {
            room_id: "!packroom:example.org".into(),
            state_key: "secret_state_key".into(),
            enabled: false,
            result: Err("raw error detail".into()),
        };
        let res_dbg = format!("{res:?}");
        assert_eq!(res_dbg, "ImagePackGlobalResult(false, ok: false)");
        assert!(!res_dbg.contains("packroom"), "{res_dbg}");
        assert!(!res_dbg.contains("secret_state_key"), "{res_dbg}");
        assert!(!res_dbg.contains("raw error detail"), "{res_dbg}");
        assert!(res.describe().contains("!packroom:example.org"));

        // Setting up recovery: neither the recovery key, nor the password, nor where the
        // key file goes, nor the web page, nor what went wrong; not even in `describe`.
        const KEY: &str = "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC";
        let commands = [
            MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
                request: 1,
                password: Some(zeroize::Zeroizing::new("hunter2".to_owned())),
            }),
            MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey {
                request: 2,
                may_lose: false,
            }),
            MatrixCmd::Devices(DevicesCmd::SaveRecoveryKey {
                request: 3,
                dir: "/home/someone/Downloads".into(),
                name: "matrix-rat-recovery-key-2026-12-11.txt".into(),
                text: zeroize::Zeroizing::new(format!("Recovery key: {KEY}")),
            }),
            MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint),
            MatrixCmd::Devices(DevicesCmd::KeyConfirmed),
            MatrixCmd::Devices(DevicesCmd::Catch {
                request: 4,
                command: CatchCmd::On {
                    key: RecoveryKey::new(KEY.to_owned()),
                    may_lose: true,
                },
            }),
            MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request: 6 }),
        ];
        let outcomes = [
            RecoveryOutcome::Done {
                key: RecoveryKey::new(KEY.to_owned()),
                old_key_left: true,
            },
            RecoveryOutcome::NeedsPassword { rejected: true },
            RecoveryOutcome::Web {
                url: Some(
                    "https://account.example.org/?action=org.matrix.cross_signing_reset".into(),
                ),
            },
            RecoveryOutcome::BackupExists,
            RecoveryOutcome::Failed("raw error detail".into()),
        ];
        let events = outcomes
            .into_iter()
            .map(|outcome| {
                MatrixEvent::Devices(DevicesEvent::Recovery {
                    request: 1,
                    outcome,
                })
            })
            .chain([
                MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
                    url: Some("https://account.example.org/approve".into()),
                }),
                MatrixEvent::Devices(DevicesEvent::RecoveryKeySaved {
                    request: 3,
                    result: Ok("/home/someone/Downloads/recovery.txt".into()),
                }),
                MatrixEvent::Devices(DevicesEvent::RecoveryKeySaved {
                    request: 3,
                    result: Err("raw error detail".into()),
                }),
                MatrixEvent::Devices(DevicesEvent::RecoveryHint),
                MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed),
                MatrixEvent::Devices(DevicesEvent::Catch {
                    request: 4,
                    outcome: CatchOutcome::Loses(RecoveryKey::new(KEY.to_owned())),
                }),
                MatrixEvent::Devices(DevicesEvent::Catch {
                    request: 5,
                    outcome: CatchOutcome::Failed("raw error detail".into()),
                }),
                MatrixEvent::Devices(DevicesEvent::CatchesAfterLogout {
                    request: 6,
                    caught: true,
                }),
            ]);
        let mut text = String::new();
        for command in &commands {
            text.push_str(&format!("{command:?} {}\n", command.describe()));
        }
        for event in events {
            text.push_str(&format!("{event:?} {}\n", event.describe()));
        }
        for secret in [
            "EsTx",
            "Key1",
            "zABC",
            "hunter2",
            "someone",
            "recovery-key",
            "recovery.txt",
            "account.example.org",
            "raw error detail",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(text.contains("SetUpRecovery(1, password: true)"), "{text}");
        assert!(
            text.contains("Recovery(1, Done(old key left: true))"),
            "{text}"
        );
        assert!(text.contains("RecoveryKeySaved(3, ok: false)"), "{text}");

        // Adding a device: neither the code, nor the digits, nor the address (which has
        // the code to approve in it); not even in `describe`.
        let commands = [
            MatrixCmd::Devices(DevicesCmd::GrantSupport { request: 1 }),
            MatrixCmd::Devices(DevicesCmd::Grant { request: 2 }),
            MatrixCmd::Devices(DevicesCmd::GrantDigits {
                request: 3,
                digits: 97,
            }),
            MatrixCmd::Devices(DevicesCmd::GrantCancel { request: 4 }),
        ];
        let steps = [
            GrantStep::Code(CodeData(b"aaaa".to_vec())),
            GrantStep::Scanned,
            GrantStep::Approve {
                address: "https://account.example.org/link?code=ABCD-EFGH".into(),
                at_login_server: false,
            },
            GrantStep::Keys,
            GrantStep::Done,
            GrantStep::Ended(GrantEnd::Expired),
        ];
        let mut text = String::new();
        for command in &commands {
            text.push_str(&format!("{command:?} {}\n", command.describe()));
        }
        for step in steps {
            let event = MatrixEvent::Devices(DevicesEvent::Grant { request: 5, step });
            text.push_str(&format!("{event:?} {}\n", event.describe()));
        }
        let event = MatrixEvent::Devices(DevicesEvent::GrantSupport {
            request: 6,
            support: GrantSupport::NotOffered,
        });
        text.push_str(&format!("{event:?} {}\n", event.describe()));
        for secret in ["97", "aaaa", "[", "account", "example", "ABCD"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        // But what happened is there to be read.
        for said in ["GrantDigits(3)", "Expired", "NotOffered"] {
            assert!(text.contains(said), "{said} not in {text}");
        }

        // The login by a code: not the code, the digits, or the code of the approval page.
        let commands = [
            MatrixCmd::LoginQr {
                request: 1,
                homeserver: "https://matrix.example.org".into(),
            },
            MatrixCmd::LoginQrDigits {
                request: 2,
                digits: 97,
            },
        ];
        let steps = [
            QrLoginStep::Code(CodeData(b"aaaa".to_vec())),
            QrLoginStep::Scanned,
            QrLoginStep::Approve {
                user_code: Some("ABCD-EFGH".into()),
            },
            QrLoginStep::Keys,
            QrLoginStep::Ended {
                end: QrLoginEnd::WrongDigits,
                left: Left::Nothing,
            },
        ];
        let mut text = String::new();
        for command in &commands {
            text.push_str(&format!("{command:?}\n"));
        }
        text.push_str(&commands[1].describe());
        for step in steps {
            let event = MatrixEvent::LoginQr { request: 5, step };
            text.push_str(&format!("{event:?} {}\n", event.describe()));
        }
        for secret in ["97", "aaaa", "[", "example", "ABCD"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        for said in ["LoginQr(1)", "LoginQrDigits(2)", "Ended(WrongDigits"] {
            assert!(text.contains(said), "{said} not in {text}");
        }

        // Changed identities: neither the room watched, nor the people and their names,
        // nor what went wrong; not even in `describe`.
        use crate::identity::{ChangedPerson, IdentityKey, Warning};
        let key = Some(IdentityKey([213; 32]));
        let commands = [
            MatrixCmd::Identity(IdentityCmd::Watch(Some(IdentityWatch {
                id: 2,
                room_id: "!hidden:example.org".into(),
            }))),
            MatrixCmd::Identity(IdentityCmd::Resolve {
                request: 5,
                user_id: "@bob:example.org".into(),
                warning: Warning::VerifiedChanged,
                key,
            }),
        ];
        let events = [
            MatrixEvent::Identity(IdentityEvent::Changed {
                watch: 2,
                people: vec![
                    ChangedPerson::new(
                        "@bob:example.org".into(),
                        Some("Bob Secret"),
                        true,
                        Warning::Changed,
                    )
                    .with_key(key),
                    ChangedPerson::new(
                        "@bob2:example.org".into(),
                        Some("Bob Secret"),
                        true,
                        Warning::Lapsed,
                    ),
                ],
                total: 3,
            }),
            MatrixEvent::Identity(IdentityEvent::Resolved {
                request: 5,
                result: Err("raw error detail".into()),
            }),
        ];
        let mut text = String::new();
        for command in &commands {
            text.push_str(&format!("{command:?} {}\n", command.describe()));
        }
        for event in &events {
            text.push_str(&format!("{event:?} {}\n", event.describe()));
        }
        for private in ["hidden", "bob", "Bob", "Secret", "raw error detail", "213"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
        assert!(
            text.contains("Identity(Resolve(request 5, VerifiedChanged))"),
            "{text}"
        );
        assert!(
            text.contains("Identity(Changed(watch 2, 2 of 3))"),
            "{text}"
        );
        // A page of history that failed says which request, and nothing of why.
        let failed = MatrixEvent::PaginateFailed {
            generation: 7,
            newer: false,
        };
        assert_eq!(format!("{failed:?}"), "PaginateFailed(generation 7)");
        let failed = MatrixEvent::PaginateFailed {
            generation: 7,
            newer: true,
        };
        assert_eq!(format!("{failed:?}"), "PaginateFailed(generation 7, newer)");
    }

    /// A sync brings several changes of the room list at once: they are summarized once
    /// together, [`ROOMS_SETTLE`] after the first, which later ones do not put off. The
    /// first rooms after a start are listed at once.
    #[test]
    fn changes_of_the_room_list_close_together_are_summarized_once() {
        let ms = std::time::Duration::from_millis;
        let start = crate::time::Instant::now();
        let mut due = RoomsDue::default();
        // Before the first rooms, a change waits as any does; its summary, of no rooms
        // yet, is not the first list.
        due.soon(start);
        assert_eq!(due.at, Some(start + ROOMS_SETTLE));
        due.made();
        assert_eq!(due.at, None);
        due.soon(start + ms(40));
        // The first rooms: at once, also with a change waiting, and nothing waits after it.
        assert!(due.rooms_came(start + ms(45)));
        due.made();
        assert_eq!(due.at, None);
        // Then rooms, a count, someone ignored: one summary for them all.
        assert!(!due.rooms_came(start + ms(100)));
        due.soon(start + ms(110));
        assert!(!due.rooms_came(start + ms(125)));
        assert_eq!(due.at, Some(start + ms(100) + ROOMS_SETTLE));
        due.made();
        assert_eq!(due.at, None);
        // The next change waits anew.
        due.soon(start + ms(200));
        assert_eq!(due.at, Some(start + ms(200) + ROOMS_SETTLE));
    }

    /// While a room is being opened its messages go first: the summary of the list waits for them,
    /// but not for long, whatever changes meanwhile, and not once the room is there.
    #[test]
    fn the_list_waits_a_moment_for_a_room_that_is_being_opened() {
        let ms = std::time::Duration::from_millis;
        let start = crate::time::Instant::now();
        let mut due = RoomsDue::default();
        assert_eq!(due.beside(true), None, "nothing to be made");
        due.soon(start);
        assert_eq!(due.beside(false), Some(start + ROOMS_SETTLE));
        let latest = Some(start + ROOMS_SETTLE + ROOM_GOES_FIRST);
        assert_eq!(due.beside(true), latest);
        due.soon(start + ms(200));
        assert_eq!(due.beside(true), latest, "put off again");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_to_a_space_is_listed_with_the_rooms_and_a_space_we_are_in_is_not() {
        use super::spaces::fake;
        let server = fake::Server::start(serde_json::json!({
            "join": {
                "!work:localhost": fake::joined(true, vec![]),
                "!rats:localhost": fake::joined(false, vec![]),
            },
            "invite": { "!club:localhost": fake::invited(true) },
            "knock": { "!guild:localhost": fake::knocked(true) },
        }))
        .await;
        let client = fake::client(&server).await;
        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        // All but one are spaces, as far as the store knows, whatever our membership.
        let spaces = rooms.iter().filter(|room| room.is_space()).count();
        assert_eq!((rooms.len(), spaces), (4, 3));
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let settings = client.notification_settings().await;
        let mut listed: Vec<(String, RoomCategory)> = summarize(
            &rooms,
            &Previews::default(),
            &names::Names::default(),
            &ignored,
            &left::LeftRooms::default(),
            &settings,
            &notify::OwnMembers::default(),
        )
        .await
        .into_iter()
        .map(|room| (room.id, room.category))
        .collect();
        listed.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            listed,
            [
                ("!club:localhost".to_owned(), RoomCategory::Invite),
                ("!guild:localhost".to_owned(), RoomCategory::Knock),
                ("!rats:localhost".to_owned(), RoomCategory::Room),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn room_display_name_on_unnamed_room_keeps_cache_empty() {
        use matrix_sdk::ruma::room_id;

        use super::spaces::fake;

        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(|request| {
                if request.method == "POST"
                    && request.path == "/_matrix/client/v3/rooms/!fresh:localhost/join"
                {
                    Some(fake::Reply::Json(
                        r#"{"room_id":"!fresh:localhost"}"#.to_owned(),
                    ))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client
            .join_room_by_id(room_id!("!fresh:localhost"))
            .await
            .unwrap();
        assert!(room.cached_display_name().is_none());

        assert_eq!(room_display_name(&room), UNNAMED_ROOM);
        assert!(
            room.cached_display_name().is_none(),
            "reading a provisional name must not write cached_display_name"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn room_display_name_returns_synced_name_and_hero_name() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_base::RoomDisplayName;

        use super::spaces::fake;

        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(move |request| {
                if request.method == "POST"
                    && request.path == "/_matrix/client/v3/rooms/!named:localhost/join"
                {
                    return Some(fake::Reply::Json(
                        r#"{"room_id":"!named:localhost"}"#.to_owned(),
                    ));
                }
                if !request.path.ends_with("/sync") {
                    return None;
                }
                if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    // First sync: an unnamed DM room with Bob as hero, no !named room yet.
                    let dm = serde_json::json!({
                        "state": { "events": [
                            fake::state("m.room.create", "", serde_json::json!({
                                "creator": fake::ME,
                                "room_version": "10",
                            })),
                            fake::state("m.room.member", fake::ME, serde_json::json!({
                                "membership": "join",
                            })),
                            {
                                "type": "m.room.member",
                                "state_key": "@bob:localhost",
                                "sender": "@bob:localhost",
                                "event_id": "$member-bob-dm",
                                "origin_server_ts": 100,
                                "content": { "membership": "join", "displayname": "Bob" },
                            },
                        ] },
                        "timeline": { "events": [], "limited": false },
                        "summary": { "m.joined_member_count": 2, "m.heroes": ["@bob:localhost"] },
                    });
                    Some(fake::Reply::Json(
                        serde_json::json!({
                            "next_batch": "s1",
                            "rooms": { "join": { "!dm:localhost": dm } },
                        })
                        .to_string(),
                    ))
                } else {
                    // Second sync: delivers m.room.name for the previously joined !named room.
                    let named = fake::joined(
                        false,
                        vec![fake::state(
                            "m.room.name",
                            "",
                            serde_json::json!({ "name": "Doctor Cache Room" }),
                        )],
                    );
                    Some(fake::Reply::Json(
                        serde_json::json!({
                            "next_batch": "s2",
                            "rooms": { "join": { "!named:localhost": named } },
                        })
                        .to_string(),
                    ))
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;

        let dm = client.get_room(room_id!("!dm:localhost")).unwrap();
        assert_eq!(
            dm.cached_display_name(),
            Some(RoomDisplayName::Calculated("Bob".to_owned()))
        );
        assert_eq!(room_display_name(&dm), "Bob");

        let named = client
            .join_room_by_id(room_id!("!named:localhost"))
            .await
            .unwrap();
        assert!(named.cached_display_name().is_none());
        assert_eq!(room_display_name(&named), "Empty Room");
        assert!(named.cached_display_name().is_none());

        client.sync_once(SyncSettings::default()).await.unwrap();
        assert_eq!(
            named.cached_display_name(),
            Some(RoomDisplayName::Named("Doctor Cache Room".to_owned()))
        );
        assert_eq!(room_display_name(&named), "Doctor Cache Room");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn summarize_leaves_unnamed_room_cached_display_name_unset() {
        use matrix_sdk::ruma::room_id;

        use super::spaces::fake;

        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(|request| {
                if request.method == "POST"
                    && request.path == "/_matrix/client/v3/rooms/!fresh:localhost/join"
                {
                    Some(fake::Reply::Json(
                        r#"{"room_id":"!fresh:localhost"}"#.to_owned(),
                    ))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let fresh = client
            .join_room_by_id(room_id!("!fresh:localhost"))
            .await
            .unwrap();
        assert!(fresh.cached_display_name().is_none());

        let rooms: Vector<RoomListItem> =
            client.rooms().into_iter().map(RoomListItem::from).collect();
        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let settings = client.notification_settings().await;
        let summaries = summarize(
            &rooms,
            &Previews::default(),
            &names::Names::default(),
            &ignored,
            &left::LeftRooms::default(),
            &settings,
            &notify::OwnMembers::default(),
        )
        .await;
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "!fresh:localhost");
        assert_eq!(summaries[0].name, "Empty Room");
        assert!(
            fresh.cached_display_name().is_none(),
            "summarize must not populate cached_display_name with Empty"
        );
    }

    /// The room list reports each room's latest message.
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn rooms_come_with_their_latest_message() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        // With the app's options: the latest-event backfill runs, as for users.
        let (handle, mut events) = spawn_app(paths, false);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        let text = format!("preview {}", std::process::id());
        let mut sent = false;
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) => {
                        let joined = rooms.iter().find(|r| !r.is_pending());
                        if let Some(room) = joined {
                            if !sent {
                                sent = true;
                                // As the app does once it is logged in.
                                handle.send(MatrixCmd::Previews(true));
                                handle.send(MatrixCmd::Send {
                                    send: 0,
                                    room_id: room.id.clone(),
                                    message: crate::format::parse(&text),
                                    reply_to: None,
                                });
                            }
                            if let Some(preview) = &room.preview
                                && preview.contains(&text)
                            {
                                return preview.clone();
                            }
                        }
                    }
                    _ => {}
                }
            }
        };
        let preview = tokio::time::timeout(Duration::from_secs(45), wait)
            .await
            .expect("timed out waiting for the latest message of a room");
        assert_eq!(preview, format!("You: {text}"));
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// End-to-end check against a local homeserver. Start one with
    /// `scripts/dev-homeserver.sh`, create the user, then run:
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn password_login_sync_and_restore() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let root = std::env::temp_dir().join(format!("matrix-rat-it-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();

        async fn until_rooms(
            events: &mut crate::matrix::MatrixEventRx,
        ) -> (bool, Vec<RoomSummary>) {
            let mut needed_login = false;
            let wait = async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::NeedLogin { .. } => needed_login = true,
                        MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                        MatrixEvent::Rooms(rooms) if !rooms.is_empty() => return rooms,
                        _ => {}
                    }
                    if needed_login {
                        return Vec::new();
                    }
                }
            };
            let rooms = tokio::time::timeout(Duration::from_secs(30), wait)
                .await
                .expect("timed out waiting for rooms");
            (needed_login, rooms)
        }

        // First run: no session, so the worker asks for a login.
        let (handle, mut events) = spawn(paths.clone());
        let (needed_login, _) = until_rooms(&mut events).await;
        assert!(needed_login);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        let (_, rooms) = until_rooms(&mut events).await;
        assert!(!rooms.is_empty());
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}

        // Second run: the saved session is restored without logging in again.
        let (handle, mut events) = spawn(paths.clone());
        let (needed_login, rooms) = until_rooms(&mut events).await;
        assert!(!needed_login, "session was not restored");
        assert!(!rooms.is_empty());
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Sends a message into the first joined room and waits for the server to confirm
    /// it. Same setup as above; the user must have joined at least one room.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn send_and_see_it_confirmed() {
        use crate::model::SendState;
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-send-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        let body = format!("integration test {}", std::process::id());
        let wait = async {
            let mut room_id = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                        let joined = rooms.iter().find(|r| !r.is_pending());
                        if let Some(room) = joined {
                            room_id = Some(room.id.clone());
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room.id.clone(),
                                generation: 1,
                            });
                            handle.send(MatrixCmd::Send {
                                send: 0,
                                room_id: room.id.clone(),
                                message: crate::format::parse(&format!("**{body}**")),
                                reply_to: None,
                            });
                        }
                    }
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        ..
                    } => {
                        // The debug output must not contain message text.
                        let debug = format!(
                            "{:?}",
                            MatrixEvent::Timeline {
                                room_id: String::new(),
                                generation: 1,
                                messages: messages.clone(),
                                reached_start: false,
                                detached: None,
                            }
                        );
                        assert!(!debug.contains(&body));
                        let confirmed = messages.iter().any(|m| {
                            m.body.contains(&body)
                                && m.state == SendState::Sent
                                && m.own
                                && m.html.as_deref().is_some_and(|h| h.contains("<strong>"))
                                && matches!(m.item, Some(ItemRef::Event(_)))
                        });
                        if confirmed {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("timed out waiting for the sent message");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// What the server has about the poll: the type and the time of each event, oldest first.
    async fn about_the_poll(client: &Client, room: &str, poll: &str) -> Vec<(String, u64)> {
        use matrix_sdk::ruma::api::client::relations::get_relating_events::v1::Request;
        use matrix_sdk::ruma::{EventId, RoomId};

        let (room, poll) = (RoomId::parse(room).unwrap(), EventId::parse(poll).unwrap());
        let answer = client.send(Request::new(room, poll)).await;
        let events = answer.expect("what is about the poll").chunk;
        let events = events.iter().rev().map(|event| {
            let kind = event.get_field("type").unwrap().unwrap();
            (kind, event.get_field("origin_server_ts").unwrap().unwrap())
        });
        events.collect()
    }

    /// A poll from start to end, and a sticker, against a real server: what the worker
    /// sends must come back through the SDK's timeline as what the UI shows. The poll is
    /// ended right after the vote in it.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_poll_is_started_voted_in_and_ended_and_a_sticker_arrives() {
        use crate::model::SendState;
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        // The sticker's picture is a real one on the server: the room it lands in is
        // shared, and every later client that shows it fetches it (an address the
        // server does not have fails each of them).
        let picture = crate::upload::tests::png(64, 64);
        let picture_size = picture.len() as u64;
        let uploader = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        uploader
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat sticker test")
            .send()
            .await
            .unwrap();
        let sticker_url = uploader
            .media()
            .upload(&mime::IMAGE_PNG, picture, None)
            .await
            .expect("the sticker's picture is uploaded")
            .content_uri
            .to_string();
        let root = std::env::temp_dir().join(format!("matrix-rat-poll-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        let question = format!("poll test {}?", std::process::id());
        let sticker = format!("sticker test {}", std::process::id());
        let wait = async {
            let mut room_id: Option<String> = None;
            let mut ending = false;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                        if let Some(room) = rooms.iter().find(|r| !r.is_pending()) {
                            room_id = Some(room.id.clone());
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room.id.clone(),
                                generation: 1,
                            });
                            handle.send(MatrixCmd::SendPoll {
                                room_id: room.id.clone(),
                                question: question.clone(),
                                answers: vec!["one".into(), "  ".into(), "two".into()],
                                disclosed: true,
                                max_selections: 1,
                            });
                            handle.send(MatrixCmd::SendSticker {
                                room_id: room.id.clone(),
                                name: sticker.clone(),
                                url: sticker_url.clone(),
                                dimensions: Some((64, 64)),
                                size: Some(picture_size),
                                mime: Some("image/png".into()),
                            });
                        }
                    }
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        ..
                    } => {
                        let room_id = room_id.clone().expect("a room is open");
                        let sticker_seen = messages.iter().any(|m| {
                            m.own
                                && m.state == SendState::Sent
                                && m.image
                                    .as_ref()
                                    .is_some_and(|image| image.sticker && image.name == sticker)
                        });
                        let Some(message) = messages.iter().find(|m| {
                            m.state == SendState::Sent
                                && m.poll.as_ref().is_some_and(|p| p.question == question)
                        }) else {
                            continue;
                        };
                        // Voting needs the event's id, which the server has to give first.
                        let Some(ItemRef::Event(poll_event_id)) = message.item.clone() else {
                            continue;
                        };
                        let poll = message.poll.as_ref().unwrap();
                        // The blank answer was dropped on the way out.
                        let texts: Vec<&str> =
                            poll.answers.iter().map(|a| a.text.as_str()).collect();
                        assert_eq!(texts, ["one", "two"]);
                        assert!(poll.disclosed && !poll.is_multi());
                        // The question is not in what a log line of this event would hold.
                        let debug = format!(
                            "{:?}",
                            MatrixEvent::Timeline {
                                room_id: String::new(),
                                generation: 1,
                                messages: messages.clone(),
                                reached_start: false,
                                detached: None,
                            }
                        );
                        assert!(!debug.contains(&question));
                        if !ending {
                            assert!(message.editable(), "an unvoted own poll can be edited");
                            ending = true;
                            handle.send(MatrixCmd::VotePoll {
                                room_id: room_id.clone(),
                                poll_event_id: poll_event_id.clone(),
                                answers: vec![poll.answers[1].id.clone()],
                            });
                            handle.send(MatrixCmd::EndPoll {
                                room_id,
                                poll_event_id,
                                number: None,
                            });
                        } else if poll.ended && sticker_seen {
                            assert_eq!(poll.winner_max(), 1);
                            assert_eq!(poll.total_voters, 1);
                            assert!(poll.answers[1].own && !poll.answers[0].own);
                            assert!(!message.editable());
                            let about = about_the_poll(&uploader, &room_id, &poll_event_id).await;
                            let kinds: Vec<_> = about.iter().map(|(kind, _)| &kind[..]).collect();
                            let plain = ["response", "end"]
                                .map(|what| format!("org.matrix.msc3381.poll.{what}"));
                            assert!(
                                kinds == plain || kinds == ["m.room.encrypted"; 2],
                                "the vote, then the end: {kinds:?}"
                            );
                            assert!(about[0].1 <= about[1].1);
                            return;
                        }
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(40), wait)
            .await
            .expect("timed out waiting for the poll and the sticker");
        // Its device is not needed any more; what it uploaded stays.
        let _ = uploader.logout().await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    struct MockMatrixServer {
        base_url: String,
        expire_soft: std::sync::Arc<std::sync::atomic::AtomicBool>,
        expire_hard: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Every sync is answered with what the client cannot read.
        bad_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Every sync gets no answer, ever: a hung server.
        stall_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Sync requests so far.
        syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// Sync requests are held, never answered, as a long poll that does not end:
        /// one goes only when the client closes it, which it does when its sync stops.
        hold_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Sync requests held now ([`Self::hold_sync`]).
        held_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// Messages sent so far (`PUT …/send/m.room.message/…`), each try.
        messages: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// Every message sent is answered 503: a passing failure.
        fail_sends: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Every sync asked from a position is answered 500: a server that fails on the
        /// session's position.
        fail_pos: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Syncs asked from no position (a fresh start of a sync session) once the server
        /// has failed on a position.
        fresh_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// Logins get a refresh token too, and every refresh is answered as one with a
        /// token used before: 403 `M_FORBIDDEN`.
        refuse_refresh: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// Before [`Self::refuse_refresh`] does so, one refresh is answered with new
        /// tokens, which run out like the first ones.
        refresh_once: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// The next message sent is held until [`Self::let_send_go`] says so, then answered
        /// as one with an access token that ran out.
        expire_send: std::sync::Arc<std::sync::atomic::AtomicBool>,
        let_send_go: std::sync::Arc<tokio::sync::Notify>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockMatrixServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl MockMatrixServer {
        async fn start(different_reauth_device: bool) -> Self {
            Self::start_inner(different_reauth_device, false).await
        }

        async fn start_with_room(different_reauth_device: bool) -> Self {
            Self::start_inner(different_reauth_device, true).await
        }

        async fn start_inner(different_reauth_device: bool, include_room: bool) -> Self {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base_url = format!("http://{addr}");
            let expire_soft = Arc::new(AtomicBool::new(false));
            let expire_hard = Arc::new(AtomicBool::new(false));
            let bad_sync = Arc::new(AtomicBool::new(false));
            let stall_sync = Arc::new(AtomicBool::new(false));
            let syncs = Arc::new(AtomicUsize::new(0));
            let hold_sync = Arc::new(AtomicBool::new(false));
            let held_syncs = Arc::new(AtomicUsize::new(0));
            let messages = Arc::new(AtomicUsize::new(0));
            let logins = Arc::new(AtomicUsize::new(0));
            let fail_sends = Arc::new(AtomicBool::new(false));
            let fail_pos = Arc::new(AtomicBool::new(false));
            let fresh_syncs = Arc::new(AtomicUsize::new(0));
            let pos_failures = Arc::new(AtomicUsize::new(0));
            let refuse_refresh = Arc::new(AtomicBool::new(false));
            let refresh_once = Arc::new(AtomicBool::new(false));
            let expire_send = Arc::new(AtomicBool::new(false));
            let let_send_go = Arc::new(tokio::sync::Notify::new());

            let es = expire_soft.clone();
            let eh = expire_hard.clone();
            let bad = bad_sync.clone();
            let stall = stall_sync.clone();
            let counted = syncs.clone();
            let hold = hold_sync.clone();
            let held = held_syncs.clone();
            let sent = messages.clone();
            let failing = fail_sends.clone();
            let failing_pos = fail_pos.clone();
            let fresh = fresh_syncs.clone();
            let pos_failed = pos_failures.clone();
            let used_refresh = refuse_refresh.clone();
            let good_refresh = refresh_once.clone();
            let expiring_send = expire_send.clone();
            let send_goes = let_send_go.clone();
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let es = es.clone();
                    let eh = eh.clone();
                    let bad = bad.clone();
                    let stall = stall.clone();
                    let counted = counted.clone();
                    let hold = hold.clone();
                    let held = held.clone();
                    let sent = sent.clone();
                    let logins = logins.clone();
                    let failing = failing.clone();
                    let sent = sent.clone();
                    let failing_pos = failing_pos.clone();
                    let fresh = fresh.clone();
                    let pos_failed = pos_failed.clone();
                    let used_refresh = used_refresh.clone();
                    let good_refresh = good_refresh.clone();
                    let expiring_send = expiring_send.clone();
                    let send_goes = send_goes.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let mut lines = req.lines();
                        let first = lines.next().unwrap_or("");
                        let mut parts = first.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let raw_path = parts.next().unwrap_or("/");
                        let path = raw_path.split('?').next().unwrap_or("/");
                        let auth_tok = lines.clone().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("authorization").then(|| {
                                v.trim()
                                    .strip_prefix("Bearer ")
                                    .unwrap_or(v.trim())
                                    .to_owned()
                            })
                        });

                        if path.contains("sync") && stall.load(Ordering::SeqCst) {
                            counted.fetch_add(1, Ordering::SeqCst);
                            // Held open, never answered.
                            let _stream = stream;
                            return std::future::pending::<()>().await;
                        }
                        let (status, body) = if path == "/_matrix/client/versions" {
                            (
                                "200 OK",
                                r#"{"versions":["v1.11"],"unstable_features":{"org.matrix.simplified_msc3575":true}}"#.to_owned(),
                            )
                        } else if path == "/_matrix/client/v3/login" && method == "GET" {
                            (
                                "200 OK",
                                r#"{"flows":[{"type":"m.login.password"}]}"#.to_owned(),
                            )
                        } else if path == "/_matrix/client/v3/login" && method == "POST" {
                            let count = logins.fetch_add(1, Ordering::SeqCst) + 1;
                            let dev = if count > 1 && different_reauth_device {
                                "OTHERDEV"
                            } else {
                                "SOFTDEV1"
                            };
                            let refresh = if used_refresh.load(Ordering::SeqCst) {
                                format!(r#","refresh_token":"ref_{count}","expires_in_ms":60000"#)
                            } else {
                                String::new()
                            };
                            (
                                "200 OK",
                                format!(
                                    r#"{{"user_id":"@alice:localhost","device_id":"{dev}","access_token":"tok_{count}"{refresh}}}"#
                                ),
                            )
                        } else if path == "/_matrix/client/v3/refresh"
                            && good_refresh.swap(false, Ordering::SeqCst)
                        {
                            (
                                "200 OK",
                                r#"{"access_token":"tok_1_again","refresh_token":"ref_1_again","expires_in_ms":60000}"#.to_owned(),
                            )
                        } else if path == "/_matrix/client/v3/refresh"
                            && used_refresh.load(Ordering::SeqCst)
                        {
                            (
                                "403 Forbidden",
                                r#"{"errcode":"M_FORBIDDEN","error":"refresh token isn't valid anymore"}"#.to_owned(),
                            )
                        } else if path.contains("sync") {
                            counted.fetch_add(1, Ordering::SeqCst);
                            if hold.load(Ordering::SeqCst) {
                                // Read on (the rest of the request may come apart) until
                                // the client closes the connection or it breaks.
                                held.fetch_add(1, Ordering::SeqCst);
                                let mut rest = [0u8; 1024];
                                while matches!(stream.read(&mut rest).await, Ok(n) if n > 0) {}
                                held.fetch_sub(1, Ordering::SeqCst);
                                return;
                            }
                            let from_pos = raw_path.contains("pos=");
                            if !from_pos && pos_failed.load(Ordering::SeqCst) > 0 {
                                fresh.fetch_add(1, Ordering::SeqCst);
                            }
                            let is_tok1 =
                                matches!(auth_tok.as_deref(), Some("tok_1" | "tok_1_again"));
                            if from_pos && failing_pos.load(Ordering::SeqCst) {
                                pos_failed.fetch_add(1, Ordering::SeqCst);
                                (
                                    "500 Internal Server Error",
                                    r#"{"errcode":"M_UNKNOWN","error":"internal"}"#.to_owned(),
                                )
                            } else if bad.load(Ordering::SeqCst) {
                                // A `pos` that is not a string: the client cannot take it in.
                                ("200 OK", r#"{"pos":5,"lists":{},"rooms":{}}"#.to_owned())
                            } else if is_tok1 && eh.load(Ordering::SeqCst) {
                                (
                                    "401 Unauthorized",
                                    r#"{"errcode":"M_UNKNOWN_TOKEN","error":"hard expired","soft_logout":false}"#.to_owned(),
                                )
                            } else if is_tok1 && es.load(Ordering::SeqCst) {
                                (
                                    "401 Unauthorized",
                                    r#"{"errcode":"M_UNKNOWN_TOKEN","error":"soft expired","soft_logout":true}"#.to_owned(),
                                )
                            } else if include_room {
                                (
                                    "200 OK",
                                    r#"{"pos":"1","lists":{"all_rooms":{"count":1}},"rooms":{"!room:localhost":{"name":"Test Room","initial":true,"required_state":[{"type":"m.room.create","state_key":"","sender":"@alice:localhost","event_id":"$c1","origin_server_ts":1,"content":{"creator":"@alice:localhost"}},{"type":"m.room.member","state_key":"@alice:localhost","sender":"@alice:localhost","event_id":"$m1","origin_server_ts":2,"content":{"membership":"join"}}],"timeline":[]}}}"#.to_owned(),
                                )
                            } else {
                                ("200 OK", r#"{"pos":"1","lists":{},"rooms":{}}"#.to_owned())
                            }
                        } else if method == "PUT" && path.contains("/send/m.room.message/") {
                            let n = sent.fetch_add(1, Ordering::SeqCst);
                            if expiring_send.swap(false, Ordering::SeqCst) {
                                send_goes.notified().await;
                                (
                                    "401 Unauthorized",
                                    r#"{"errcode":"M_UNKNOWN_TOKEN","error":"expired","soft_logout":true}"#.to_owned(),
                                )
                            } else if failing.load(Ordering::SeqCst) {
                                (
                                    "503 Service Unavailable",
                                    r#"{"errcode":"M_UNKNOWN","error":"unavailable"}"#.to_owned(),
                                )
                            } else {
                                ("200 OK", format!(r#"{{"event_id":"$sent{n}:localhost"}}"#))
                            }
                        } else if method == "GET" && path.contains("/state/m.room.encryption") {
                            // No room here is encrypted: sending asks before it sends.
                            (
                                "404 Not Found",
                                r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                            )
                        } else if path.starts_with("/_matrix/client/") {
                            ("200 OK", "{}".to_owned())
                        } else {
                            ("404 Not Found", "{}".to_owned())
                        };

                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            Self {
                base_url,
                expire_soft,
                expire_hard,
                bad_sync,
                stall_sync,
                syncs,
                hold_sync,
                held_syncs,
                messages,
                fail_sends,
                fail_pos,
                fresh_syncs,
                refuse_refresh,
                refresh_once,
                expire_send,
                let_send_go,
                task,
            }
        }
    }

    async fn store_ed25519_key(paths: &Paths, homeserver: &str, passphrase: &str) -> String {
        let client = matrix_sdk::Client::builder()
            .homeserver_url(homeserver)
            .sqlite_store(paths.store_dir(), Some(passphrase))
            .build()
            .await
            .unwrap();
        let meta = matrix_sdk::SessionMeta {
            user_id: "@alice:localhost".try_into().unwrap(),
            device_id: "SOFTDEV1".into(),
        };
        let session =
            matrix_sdk::AuthSession::Matrix(matrix_sdk::authentication::matrix::MatrixSession {
                meta,
                tokens: matrix_sdk::authentication::SessionTokens {
                    access_token: "inspect".into(),
                    refresh_token: None,
                },
            });
        client.restore_session(session).await.unwrap();
        client.encryption().ed25519_key().await.unwrap_or_default()
    }

    /// A failed save of refreshed tokens is said, and tried again on a timer until it
    /// works (C3-10); a save that works is said once, and nothing more until the next
    /// failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_token_save_is_said_and_tried_again_until_it_works() {
        use std::sync::{Arc, Mutex};
        let (news, changes) = tokio::sync::broadcast::channel(4);
        // Taken from the end: fails twice, then works; later fails once, then works.
        use TokensSave::{Failed, Saved};
        let results = Arc::new(Mutex::new(vec![Saved, Failed, Saved, Failed, Failed]));
        let told = Arc::new(Mutex::new(Vec::new()));
        let saver = tokio::spawn(keep_tokens_saved(
            changes,
            {
                let results = results.clone();
                move || std::future::ready(results.lock().unwrap().pop().unwrap_or(Saved))
            },
            {
                let told = told.clone();
                move |saved| told.lock().unwrap().push(saved)
            },
            Duration::from_millis(20),
        ));
        let wait_for = |count: usize| {
            let told = told.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while told.lock().unwrap().len() < count {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("told in time");
            }
        };
        news.send(SessionChange::TokensRefreshed).unwrap();
        // Failed: said; tried again by itself, failed, tried again, worked: said.
        wait_for(2).await;
        assert_eq!(*told.lock().unwrap(), [false, true]);
        assert_eq!(results.lock().unwrap().len(), 2, "three saves so far");
        // Once saved, it waits for news; the next failure is said again.
        news.send(SessionChange::TokensRefreshed).unwrap();
        wait_for(4).await;
        assert_eq!(*told.lock().unwrap(), [false, true, false, true]);
        drop(news);
        tokio::time::timeout(Duration::from_secs(5), saver)
            .await
            .expect("ends with its news")
            .unwrap();
        assert_eq!(
            format!("{:?}", MatrixEvent::SessionSaved(false)),
            "SessionSaved(false)"
        );
    }

    /// A token saver behind a write fence that is up, with news of refreshed tokens.
    struct FencedSaver {
        news: tokio::sync::broadcast::Sender<SessionChange>,
        fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
        saves: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        told: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
        again: tokio::sync::watch::Sender<bool>,
        saver: tokio::task::JoinHandle<()>,
    }

    impl FencedSaver {
        fn start() -> Self {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

            let (news, changes) = tokio::sync::broadcast::channel(4);
            let fenced = Arc::new(AtomicBool::new(true));
            let saves = Arc::new(AtomicUsize::new(0));
            let told = Arc::new(std::sync::Mutex::new(Vec::new()));
            let again = tokio::sync::watch::Sender::new(true);
            let saver = tokio::spawn(keep_tokens_saved_with_initial(
                changes,
                false,
                Unfenced::of(&again),
                {
                    let (fenced, saves) = (fenced.clone(), saves.clone());
                    move || {
                        let (fenced, saves) = (fenced.clone(), saves.clone());
                        save_unless_fenced(move || fenced.load(Ordering::SeqCst), async move {
                            saves.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                    }
                },
                {
                    let told = told.clone();
                    move |saved| told.lock().unwrap().push(saved)
                },
                TOKENS_RETRY,
            ));
            news.send(SessionChange::TokensRefreshed).unwrap();
            Self {
                news,
                fenced,
                saves,
                told,
                again,
                saver,
            }
        }

        fn saves(&self) -> usize {
            self.saves.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn fence_down(&self) {
            self.fenced
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }

        /// The saver ends with the news.
        async fn end(self) {
            drop(self.news);
            self.saver.await.unwrap();
        }
    }

    /// Tokens refreshed while the write fence is up are still to be saved: once, at the next
    /// try after the fence is down, and at once when a resume asks for it. The user is told
    /// of no failure, as nothing failed.
    #[tokio::test(start_paused = true)]
    async fn a_save_the_fence_put_off_is_made_once_when_the_fence_is_down() {
        for asked in [false, true] {
            let saver = FencedSaver::start();
            // Between two tries, so that none is due at the same time as a check here.
            tokio::time::sleep(TOKENS_RETRY * 5 + TOKENS_RETRY / 2).await;
            assert_eq!(saver.saves(), 0, "fenced: nothing is saved");
            assert!(
                saver.told.lock().unwrap().is_empty(),
                "and no failure is told"
            );

            saver.fence_down();
            if asked {
                saver.again.send_replace(false);
                tokio::time::sleep(Duration::from_millis(1)).await;
            } else {
                tokio::time::sleep(TOKENS_RETRY).await;
            }
            assert_eq!(saver.saves(), 1, "asked: {asked}");
            tokio::time::sleep(TOKENS_RETRY * 5).await;
            assert_eq!(saver.saves(), 1, "saved once, not again");
            assert_eq!(*saver.told.lock().unwrap(), [true]);
            saver.end().await;
        }
    }

    /// After a long freeze the time to try again is over at the moment the resume asks: one
    /// save answers both. (Many times over, as the two would otherwise take turns by chance.)
    #[tokio::test(start_paused = true)]
    async fn a_resume_at_the_time_of_the_next_try_saves_once() {
        for _ in 0..64 {
            let saver = FencedSaver::start();
            tokio::time::sleep(TOKENS_RETRY * 5).await;
            saver.fence_down();
            saver.again.send_replace(false);
            tokio::time::sleep(TOKENS_RETRY * 5).await;
            assert_eq!(saver.saves(), 1);
            saver.end().await;
        }
    }

    /// A resume with nothing to make up for saves nothing: another page may have refreshed
    /// the tokens while this one was frozen.
    #[tokio::test(start_paused = true)]
    async fn a_resume_after_which_no_save_is_owed_saves_nothing() {
        let saver = FencedSaver::start();
        saver.fence_down();
        tokio::time::sleep(TOKENS_RETRY * 2).await;
        assert_eq!(saver.saves(), 1, "the refreshed tokens");
        saver.again.send_replace(false);
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        assert_eq!(saver.saves(), 1, "nothing was put off");
        // The next news is saved as ever.
        saver.news.send(SessionChange::TokensRefreshed).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(saver.saves(), 2);
        saver.end().await;
    }

    /// The fence comes up while a save waits for its turn, and the save is refused for it:
    /// put off, not failed. A save refused without a fence did fail.
    #[tokio::test]
    async fn a_save_refused_because_the_fence_came_up_is_not_a_failed_one() {
        use std::sync::atomic::{AtomicBool, Ordering};

        for (comes_up, outcome) in [(true, TokensSave::Fenced), (false, TokensSave::Failed)] {
            let fenced = AtomicBool::new(false);
            let save = async {
                fenced.store(comes_up, Ordering::SeqCst);
                Err(anyhow!("refused"))
            };
            assert_eq!(
                save_unless_fenced(|| fenced.load(Ordering::SeqCst), save).await,
                outcome
            );
        }
    }

    /// A start that could not open the saved session tidies nothing away and waits:
    /// "Try again" restores again, from the start; a login is refused only when a newer
    /// matrix-rat wrote the session.
    #[tokio::test(flavor = "multi_thread")]
    async fn try_again_after_a_blocked_start_restores_again() {
        let root = std::env::temp_dir().join(format!("matrix-rat-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "retrytest".into(),
        };
        paths.create_dirs().unwrap();
        std::fs::write(paths.session_file(), b"not a session").unwrap();
        std::fs::create_dir_all(paths.store_dir()).unwrap();
        std::fs::write(paths.store_dir().join("db"), b"keys").unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                first,
                MatrixEvent::Blocked {
                    hold: Hold::Unusable,
                    ..
                }
            ),
            "{first:?}"
        );
        // Nothing was tidied away.
        assert_eq!(
            std::fs::read(paths.session_file()).unwrap(),
            b"not a session"
        );
        assert_eq!(
            std::fs::read(paths.store_dir().join("db")).unwrap(),
            b"keys"
        );
        assert!(events.try_recv().is_err());

        // Mended meanwhile (here: the damaged file moved away by hand): Try again.
        std::fs::remove_file(paths.session_file()).unwrap();
        handle.send(MatrixCmd::RetryRestore);
        let again = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(again, MatrixEvent::NeedLogin { .. }), "{again:?}");
        // On a login screen that is not after a blocked start, it is nothing.
        handle.send(MatrixCmd::RetryRestore);
        handle.send(MatrixCmd::Shutdown);
        while let Some(event) = events.recv().await {
            assert!(
                !matches!(
                    event,
                    MatrixEvent::NeedLogin { .. } | MatrixEvent::Blocked { .. }
                ),
                "{event:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A start blocked by a newer matrix-rat's profile takes no login of any kind (it
    /// would set that profile aside): each says why, and nothing of the profile changes;
    /// "Try again" still restores again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_profile_of_a_newer_matrix_rat_takes_no_login() {
        let root = std::env::temp_dir().join(format!("matrix-rat-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "newertest".into(),
        };
        paths.create_dirs().unwrap();
        let newer = r#"{"format":99,"since":"9.1.0"}"#;
        std::fs::write(paths.data_dir.join("format"), newer).unwrap();
        std::fs::write(paths.session_file(), b"a newer session").unwrap();
        std::fs::create_dir_all(paths.store_dir()).unwrap();
        std::fs::write(paths.store_dir().join("db"), b"keys").unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                first,
                MatrixEvent::Blocked {
                    hold: Hold::Newer,
                    ..
                }
            ),
            "{first:?}"
        );
        for login in [
            MatrixCmd::LoginPassword {
                homeserver: "http://127.0.0.1:9".to_owned(),
                username: "alice".to_owned(),
                password: Secret::new("alicepass".to_owned()),
            },
            MatrixCmd::LoginBrowser {
                homeserver: "http://127.0.0.1:9".to_owned(),
            },
            MatrixCmd::LoginQr {
                request: 1,
                homeserver: "http://127.0.0.1:9".to_owned(),
            },
        ] {
            handle.send(login);
            let answer = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap()
                .unwrap();
            let MatrixEvent::LoginFailed(why) = answer else {
                panic!("a login was taken: {answer:?}");
            };
            assert_eq!(why, NEWER_NO_LOGIN);
            assert!(events.try_recv().is_err());
        }
        // Nothing of the profile changed.
        assert_eq!(
            std::fs::read_to_string(paths.data_dir.join("format")).unwrap(),
            newer
        );
        assert_eq!(
            std::fs::read(paths.session_file()).unwrap(),
            b"a newer session"
        );
        assert_eq!(
            std::fs::read(paths.store_dir().join("db")).unwrap(),
            b"keys"
        );
        let entries = std::fs::read_dir(&paths.data_dir).unwrap().count();
        handle.send(MatrixCmd::RetryRestore);
        let again = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                again,
                MatrixEvent::Blocked {
                    hold: Hold::Newer,
                    ..
                }
            ),
            "{again:?}"
        );
        assert_eq!(std::fs::read_dir(&paths.data_dir).unwrap().count(), entries);
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The sync keeps failing in the app (on an iPhone, 2026-12-03, the event cache held what
    /// its store never got; here the server sends what the app cannot read). The SDK's
    /// offline mode started the sync again at once each time, about once a second, and the
    /// bar blinked. Now: a few
    /// starts with pauses that grow, offline said once after the grace and nothing else
    /// meanwhile, what failed told (and a reload offered from the third failure), and once
    /// the server answers well again, synced after the sync has held.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sync_that_keeps_failing_slows_down_and_says_offline_once() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-flap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "flaptest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for initial sync");
        // What the start still had on its way (a second `Synced`: the first state is told
        // once by itself and once by its subscriber).
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                events.recv().await.expect("worker stopped");
            }
        })
        .await;

        // Failing for 9 s: failures at about 0, 0, 1, 3 and 7 s.
        server.bad_sync.store(true, Ordering::SeqCst);
        let before = server.syncs.load(Ordering::SeqCst);
        let began = crate::time::Instant::now();
        let mut statuses = Vec::new();
        let mut troubles = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(9), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Sync(status) => statuses.push((began.elapsed(), status)),
                    MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    _ => {}
                }
            }
        })
        .await;
        let requests = server.syncs.load(Ordering::SeqCst) - before;
        // Two syncs per start (the room list's and the encryption's), five starts or so;
        // the SDK's own mode: one start per answer, hundreds in 9 s against this server.
        assert!(
            (3..=24).contains(&requests),
            "{requests} sync requests in 9 s"
        );
        assert_eq!(
            statuses
                .iter()
                .map(|(_, status)| status)
                .collect::<Vec<_>>(),
            [&SyncStatus::Offline],
            "{statuses:?}"
        );
        let offline_after = statuses[0].0;
        assert!(
            offline_after >= sync_retry::GRACE && offline_after < Duration::from_secs(5),
            "offline after {offline_after:?}"
        );
        assert!((4..=7).contains(&troubles.len()), "{troubles:?}");
        for (n, trouble) in troubles.iter().enumerate() {
            assert_eq!(trouble.why, "unreadable answer");
            assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
            assert_eq!(
                trouble.reload,
                trouble.in_a_row >= sync_retry::RELOAD_AFTER,
                "{trouble:?}"
            );
        }

        // The server is well again, and the app comes back to the page: the start comes
        // at once, and the bar says synced once the sync has held.
        server.bad_sync.store(false, Ordering::SeqCst);
        handle.send(MatrixCmd::NudgeSync);
        let back = crate::time::Instant::now();
        let mut reload_withdrawn = false;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    MatrixEvent::Sync(other) => panic!("{other:?} before synced"),
                    MatrixEvent::SyncTrouble(trouble) => {
                        assert!(!trouble.reload, "{trouble:?}");
                        reload_withdrawn = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for the sync to hold again");
        assert!(back.elapsed() >= sync_retry::SETTLE, "{:?}", back.elapsed());
        // The withdrawal comes right after `Synced`.
        if !reload_withdrawn {
            let trouble = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let MatrixEvent::SyncTrouble(trouble) =
                        events.recv().await.expect("worker stopped")
                    {
                        return trouble;
                    }
                }
            })
            .await
            .expect("the reload offer is withdrawn");
            assert!(!trouble.reload);
        }

        handle.send(MatrixCmd::Shutdown);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// After a session failed, the worker waits a moment before it tries again: a message
    /// or files handed over meanwhile have no session to go in either, and are answered
    /// at once as not sent, so that they go back to their conversation. A shutdown ends
    /// the wait. Before, they were dropped there without a word.
    #[tokio::test]
    async fn a_message_while_a_failed_session_waits_to_be_tried_again_is_answered_as_not_sent() {
        let (commands, mut receiver) = unbounded_channel();
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let mut options = WorkerOptions::agent(SecretStoreMode::File);
        let history = options.search_history;
        commands
            .send(MatrixCmd::Send {
                send: 5,
                room_id: "!room:localhost".into(),
                message: crate::format::parse("hello"),
                reply_to: None,
            })
            .unwrap();
        commands
            .send(MatrixCmd::SearchHistory { enabled: !history })
            .unwrap();
        let pause = Duration::from_millis(100);
        assert!(matches!(
            wait_session_error_retry(&mut receiver, &mut options.search_history, &events, pause)
                .await,
            ErrorRetryAction::Retry
        ));
        match answers.try_recv() {
            Ok(MatrixEvent::TextNotSent { send, reason }) => {
                assert_eq!((send, reason.as_str()), (5, RESTARTING));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(options.search_history, !history);

        commands.send(MatrixCmd::Shutdown).unwrap();
        let pause = Duration::from_secs(600);
        assert!(matches!(
            wait_session_error_retry(&mut receiver, &mut options.search_history, &events, pause)
                .await,
            ErrorRetryAction::Shutdown
        ));
    }

    /// What the app notes of big uploads is let go without a word while a session
    /// restarts: the page says it again in full when it resumes
    /// (`App::renote_big_uploads`), and a start begins with no notes.
    #[test]
    fn notes_of_big_uploads_while_a_session_restarts_are_left_to_the_next_resume_or_start() {
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        for command in [
            BigUploadCmd::Waiting {
                room_id: "!room:localhost".into(),
                files: vec![WaitingFile {
                    upload: 5,
                    name: "film.mp4".into(),
                    size: 9,
                }],
            },
            BigUploadCmd::Forget { uploads: vec![5] },
            BigUploadCmd::Told,
            BigUploadCmd::Keep { uploads: vec![5] },
        ] {
            refuse_command_during_restart(MatrixCmd::BigUpload(command), &events);
        }
        assert!(answers.try_recv().is_err());
    }

    /// It is not shown as ended before the server says so, and the app has said that it ends it.
    #[test]
    fn the_end_of_a_poll_is_refused_with_a_word_while_a_session_restarts() {
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let command = MatrixCmd::EndPoll {
            room_id: "!room:localhost".into(),
            poll_event_id: "$poll".into(),
            number: None,
        };
        refuse_command_during_restart(command, &events);
        match answers.try_recv() {
            Ok(MatrixEvent::ActionFailed(why)) => {
                assert_eq!(why, "Could not end poll: the connection restarts");
            }
            other => panic!("{other:?}"),
        }
    }

    /// Whatever is refused while a session starts again gives the same reason, so the
    /// toasts read alike.
    #[test]
    fn commands_refused_while_a_session_restarts_give_one_reason() {
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        refuse_command_during_restart(
            MatrixCmd::Send {
                send: 1,
                room_id: "!room:localhost".into(),
                message: crate::format::parse("hello"),
                reply_to: None,
            },
            &events,
        );
        refuse_command_during_restart(
            MatrixCmd::SendFiles {
                metadata: Metadata::Keep,
                send: 2,
                room_id: "!room:localhost".into(),
                files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
                caption: None,
                reply_to: None,
                noted: Vec::new(),
            },
            &events,
        );
        refuse_command_during_restart(
            MatrixCmd::Collect(CollectCmd::Archive {
                request: 3,
                room_id: "!room:localhost".into(),
                span: crate::collect::Span::Days(7),
                to: crate::files::SaveTo::Dir("/nowhere".into()),
                room_name: "Plans".into(),
                file_name: "Plans.md".into(),
            }),
            &events,
        );
        let mut reasons = Vec::new();
        while let Ok(answer) = answers.try_recv() {
            reasons.push(match answer {
                MatrixEvent::TextNotSent { reason, .. }
                | MatrixEvent::FilesNotSent { reason, .. } => reason,
                MatrixEvent::Collect(CollectEvent::Archived {
                    result: Err(reason),
                    ..
                }) => reason,
                other => panic!("{other:?}"),
            });
        }
        assert_eq!(reasons, [RESTARTING; 3]);
    }

    /// A message or files handed over while there is no session (here: before the login,
    /// and while one is under way) are answered at once as not sent, so that they go
    /// back to their conversation; a big upload fails, to be tried again. Before, they
    /// were dropped without a word: the text was gone, and the app waited for an answer
    /// for good (a reload held, the files kept on disk).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_with_no_session_to_go_in_is_answered_as_not_sent() {
        use crate::files::PickedFile;

        let root =
            std::env::temp_dir().join(format!("matrix-rat-nosession-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "nosessiontest".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        let send = |send: u64| MatrixCmd::Send {
            send,
            room_id: "!room:localhost".into(),
            message: crate::format::parse("hello"),
            reply_to: None,
        };
        let files = |send: u64| MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send,
            room_id: "!room:localhost".into(),
            files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        };
        let change = |send: u64| MatrixCmd::Edit {
            send,
            room_id: "!room:localhost".into(),
            item: ItemRef::Event("$ours:localhost".into()),
            message: crate::format::parse("better"),
        };
        let in_thread = |command: MatrixCmd| MatrixCmd::InThread {
            root: "$root:localhost".into(),
            command: Box::new(command),
        };
        // What came back, in order: texts and files by number, big uploads by theirs.
        async fn answers(events: &mut crate::matrix::MatrixEventRx, count: usize) -> Vec<String> {
            let mut answered = Vec::new();
            tokio::time::timeout(Duration::from_secs(10), async {
                while answered.len() < count {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::TextNotSent { send, reason }
                        | MatrixEvent::FilesNotSent { send, reason } => {
                            assert_eq!(reason, "Could not send: not connected");
                            answered.push(format!("not sent {send}"));
                        }
                        MatrixEvent::EditNotSent { send, .. } => {
                            answered.push(format!("not changed {send}"));
                        }
                        MatrixEvent::BigUpload(update) => {
                            assert_eq!(
                                update.state,
                                BigUploadState::Failed("Could not send: not connected".into())
                            );
                            answered.push(format!("upload {} failed", update.upload));
                        }
                        MatrixEvent::TextQueued(send) => panic!("{send} was queued"),
                        MatrixEvent::FilesSent(send) => panic!("{send} was sent"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("all are answered");
            answered
        }

        // Before a login.
        handle.send(send(5));
        handle.send(in_thread(send(6)));
        handle.send(files(7));
        handle.send(in_thread(files(8)));
        handle.send(change(11));
        handle.send(in_thread(change(12)));
        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Start {
            metadata: Metadata::Keep,
            upload: 1,
            attempt: 2,
            room_id: "!room:localhost".into(),
            file: PickedFile::from_bytes("film.mp4", "video/mp4", vec![7; 10]),
            caption: None,
            reply_to: None,
        }));
        assert_eq!(
            answers(&mut events, 7).await,
            [
                "not sent 5",
                "not sent 6",
                "not sent 7",
                "not sent 8",
                "not changed 11",
                "not changed 12",
                "upload 1 failed"
            ]
        );

        // While a login is under way (to a server that never answers).
        let server = spaces::fake::Server::answering(
            serde_json::json!({}),
            Box::new(|_| Some(spaces::fake::Reply::Never)),
        )
        .await;
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".to_owned(),
            password: "alicepass".to_owned().into(),
        });
        // Until the server has been asked, the login may not be under way yet.
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.requests().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the login asks the server");
        handle.send(send(9));
        handle.send(files(10));
        assert_eq!(answers(&mut events, 2).await, ["not sent 9", "not sent 10"]);
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A message the send queue kept from an earlier run (the app was closed, or
    /// ended, before it went) goes out at the next start, also when its room is never
    /// opened. Before, it waited until the room's timeline was built, which only
    /// opening the room does.
    #[test]
    fn a_message_kept_from_an_earlier_run_goes_out_at_the_next_start() {
        // With a room in its store, the worker of a test build went deeper than the 2 MiB
        // a thread of tokio's has by default (it overflowed in the 20 s the test waits
        // without the fix, which aborts every test of the run): its threads get more.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .thread_stack_size(16 << 20)
            .enable_all()
            .build()
            .unwrap();
        let test = runtime.spawn(message_kept_from_an_earlier_run_goes_out());
        if let Err(err) = runtime.block_on(test) {
            std::panic::resume_unwind(err.into_panic());
        }
    }

    async fn message_kept_from_an_earlier_run_goes_out() {
        use std::sync::atomic::Ordering;
        const ROOM: &str = "!waited:localhost";

        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-waited-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "waitedtest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for the first sync");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}

        // The earlier run: a room it was in, and a message for it that the queue held
        // when the app ended (here the queue is off, so it never goes).
        let passphrase: String = {
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
            v["passphrase"].as_str().unwrap().to_owned()
        };
        {
            let rooms = spaces::fake::Server::start(
                serde_json::json!({ "join": { ROOM: spaces::fake::joined(false, vec![]) } }),
            )
            .await;
            let client = matrix_sdk::Client::builder()
                .homeserver_url(&rooms.url)
                .sqlite_store(paths.store_dir(), Some(&passphrase))
                .build()
                .await
                .unwrap();
            let session = matrix_sdk::AuthSession::Matrix(
                matrix_sdk::authentication::matrix::MatrixSession {
                    meta: matrix_sdk::SessionMeta {
                        user_id: "@alice:localhost".try_into().unwrap(),
                        device_id: "SOFTDEV1".into(),
                    },
                    tokens: matrix_sdk::authentication::SessionTokens {
                        access_token: "tok_1".into(),
                        refresh_token: None,
                    },
                },
            );
            client.restore_session(session).await.unwrap();
            client
                .sync_once(matrix_sdk::config::SyncSettings::default())
                .await
                .unwrap();
            client.send_queue().set_enabled(false).await;
            let room_id = <&matrix_sdk::ruma::RoomId>::try_from(ROOM).unwrap();
            let room = client.get_room(room_id).expect("the room is known");
            room.send_queue()
                .send(
                    matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(
                        "kept",
                    )
                    .into(),
                )
                .await
                .unwrap();
            assert_eq!(server.messages.load(Ordering::SeqCst), 0);
        }

        // The next start sends it, with nothing opened.
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        let sent = tokio::time::timeout(Duration::from_secs(20), async {
            while server.messages.load(Ordering::SeqCst) == 0 {
                tokio::select! {
                    Some(event) = events.recv() => {
                        if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = event {
                            panic!("{e}");
                        }
                    }
                    () = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            sent.is_ok(),
            "the message kept from the earlier run was not sent"
        );
    }

    /// A sync whose requests get no answer (a hung server, a black-holed network) is
    /// noticed: the app is told it timed out, the sync starts again at once (each time
    /// the watchdog's wait is over), and the bar says offline after the grace. Before, it said
    /// "Synced" all along: for good in the browser, natively for about three minutes. Once
    /// the server answers again, synced.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stalled_sync_is_noticed_and_started_again() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-stall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "stalltest".into(),
        };
        paths.create_dirs().unwrap();
        let options = WorkerOptions {
            sync_stall: Duration::from_secs(2),
            ..WorkerOptions::agent(SecretStoreMode::File)
        };
        let (handle, mut events) = spawn_with(paths.clone(), options);
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for initial sync");
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                events.recv().await.expect("worker stopped");
            }
        })
        .await;

        server.stall_sync.store(true, Ordering::SeqCst);
        let trouble = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::SyncTrouble(trouble) => return trouble,
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("a sync that gets no answer is noticed");
        assert_eq!(trouble.why, "timed out");
        assert_eq!(trouble.in_a_row, 1);
        assert!(!trouble.reload, "a stall is not the app's own: {trouble:?}");
        // Started again: new requests come (and hang too).
        let asked = server.syncs.load(Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(5), async {
            while server.syncs.load(Ordering::SeqCst) <= asked {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the stalled sync is started again");
        // Still nothing: offline, said once, and more failures told.
        let mut troubles = vec![trouble];
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Sync(SyncStatus::Offline) => return,
                    MatrixEvent::Sync(other) => panic!("{other:?} while it stalls"),
                    MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                    _ => {}
                }
            }
        })
        .await
        .expect("offline after the grace");

        // The server answers again: synced once the sync has held.
        server.stall_sync.store(false, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                    _ => {}
                }
            }
        })
        .await
        .expect("synced again once the server answers");
        for (n, trouble) in troubles.iter().enumerate() {
            assert_eq!(trouble.why, "timed out", "{trouble:?}");
            assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
            assert!(!trouble.reload, "{trouble:?}");
        }

        handle.send(MatrixCmd::Shutdown);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A big profile takes a while from the start of the sync until the worker listens to it,
    /// and a server nearby answers before that: that answer counts, as the next one may be a
    /// long poll away.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_that_comes_while_the_worker_starts_is_heard() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-early-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "earlytest".into(),
        };
        paths.create_dirs().unwrap();
        let options = WorkerOptions {
            sync_patience: Duration::from_secs(2),
            start_takes: Duration::from_secs(2),
            ..WorkerOptions::agent(SecretStoreMode::File)
        };
        let (handle, mut events) = spawn_with(paths.clone(), options);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let said = tokio::time::timeout(Duration::from_secs(20), async {
            // The sync has had its first answers by the fourth request; from then on there are
            // none.
            while server.syncs.load(Ordering::SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            server.stall_sync.store(true, Ordering::SeqCst);
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Connecting) => {}
                    MatrixEvent::Sync(status) => return status,
                    _ => {}
                }
            }
        });
        assert_eq!(said.await.expect("no word of the sync"), SyncStatus::Synced);

        handle.send(MatrixCmd::Shutdown);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// "Synced" stands for answers of the server, not for a sync that was started: a server
    /// that takes the requests and never answers is connecting, then without an answer, and
    /// synced only once it does answer. A browser that loses its network is offline at once,
    /// not when a request on its way fails, and back as soon as the server answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_never_answers_the_sync_is_not_called_synced() {
        use std::sync::atomic::Ordering;

        /// The next `count` words of the bar.
        async fn says(events: &mut MatrixEventRx, count: usize) -> Vec<SyncStatus> {
            let mut said = Vec::new();
            tokio::time::timeout(Duration::from_secs(20), async {
                while said.len() < count {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                        MatrixEvent::Sync(status) if said.last() != Some(&status) => {
                            said.push(status);
                        }
                        _ => {}
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("the bar said {said:?}, and nothing more"));
            said
        }

        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-silence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "silencetest".into(),
        };
        paths.create_dirs().unwrap();
        let options = WorkerOptions {
            sync_patience: Duration::from_secs(2),
            sync_stall: Duration::from_secs(5),
            ..WorkerOptions::agent(SecretStoreMode::File)
        };
        let (handle, mut events) = spawn_with(paths.clone(), options);
        server.stall_sync.store(true, Ordering::SeqCst);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        assert_eq!(
            says(&mut events, 2).await,
            [SyncStatus::Connecting, SyncStatus::NoAnswer]
        );
        // What waits hangs for good; the watchdog's start is the first that is answered (it
        // may be offline for a moment, on a machine that takes long over the start).
        server.stall_sync.store(false, Ordering::SeqCst);
        let mut said = says(&mut events, 1).await;
        if said == [SyncStatus::Offline] {
            said = says(&mut events, 1).await;
        }
        assert_eq!(said, [SyncStatus::Synced]);

        handle.send(MatrixCmd::NetworkGone);
        assert_eq!(says(&mut events, 1).await, [SyncStatus::Offline]);
        handle.send(MatrixCmd::NudgeSync);
        assert_eq!(says(&mut events, 1).await, [SyncStatus::Synced]);

        handle.send(MatrixCmd::Shutdown);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A server that fails on the session's position for good (its own error, 500, start
    /// after start: Continuwuity did so on 2026-12-17) gets fresh sync sessions, which it
    /// answers, and the sync comes back. Asked from that position again and again, as the
    /// SDK does by itself, it never came back, nor did what changed meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sync_the_server_fails_on_for_good_starts_anew_and_comes_back() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let root =
            std::env::temp_dir().join(format!("matrix-rat-sync-anew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "syncanew".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("the first sync");
        // Both sync sessions run from a position by now (the mock answers at once).
        tokio::time::sleep(Duration::from_secs(1)).await;

        server.fail_pos.store(true, Ordering::SeqCst);
        let mut failed = 0_u32;
        tokio::time::timeout(Duration::from_secs(30), async {
            while server.fresh_syncs.load(Ordering::SeqCst) == 0 {
                tokio::select! {
                    event = events.recv() => {
                        if let MatrixEvent::SyncTrouble(_) = event.expect("worker stopped") {
                            failed += 1;
                        }
                    }
                    () = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("the sessions never started anew ({failed} failures told meanwhile)")
        });
        assert!(
            failed >= 2,
            "the sessions start anew only after failures: {failed}"
        );
        server.fail_pos.store(false, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let MatrixEvent::Sync(SyncStatus::Synced) =
                    events.recv().await.expect("worker stopped")
                {
                    return;
                }
            }
        })
        .await
        .expect("synced again");

        handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while events.recv().await.is_some() {}
        })
        .await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A room's send queue that a passing failure stopped is started again by the retry
    /// only while the session may write: while the tab is frozen (the sync paused) the
    /// restart waits, and the message goes out once the tab is back. Started at once, it
    /// sent while the page was frozen (a room's queue runs on its own flag).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_send_queue_is_not_started_again_while_the_sync_is_paused() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start_with_room(false).await;
        server.fail_sends.store(true, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("matrix-rat-send-paused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "sendpaused".into(),
        };
        paths.create_dirs().unwrap();
        // Long enough that the sync is paused well before it is over.
        const PAUSES: [Duration; 1] = [Duration::from_secs(1)];
        let options = WorkerOptions {
            send_retry_pauses: &PAUSES,
            // A paused sync brings no room list: a restart would wait that long for it.
            list_patience: Duration::ZERO,
            ..WorkerOptions::agent(SecretStoreMode::File)
        };
        let (handle, mut events) = spawn_with(paths.clone(), options);
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut synced = false;
            let mut saw_room = false;
            while !(synced && saw_room) {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().any(|r| r.id == "!room:localhost") =>
                    {
                        saw_room = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("initial sync with room");
        // A message is sent from an open room, as in the app.
        handle.send(MatrixCmd::OpenRoom {
            room_id: "!room:localhost".to_owned(),
            generation: 1,
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let MatrixEvent::Timeline { generation: 1, .. } =
                    events.recv().await.expect("worker stopped")
                {
                    return;
                }
            }
        })
        .await
        .expect("the room's timeline");
        // The worker's events are not looked at from here on; they must not fill up.
        let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });

        handle.send(MatrixCmd::Send {
            room_id: "!room:localhost".to_owned(),
            message: Outgoing::Text {
                plain: "through the trouble".to_owned(),
                html: None,
                mentions: None,
            },
            reply_to: None,
            send: 1,
        });
        // The send queue's own tries fail, and it stops the room's queue; the syncs go on
        // answering, so the retry's first pause starts.
        tokio::time::timeout(Duration::from_secs(30), async {
            while server.messages.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the send queue's own tries");
        tokio::time::sleep(Duration::from_millis(100)).await;
        handle.send(MatrixCmd::PauseSync);
        server.fail_sends.store(false, Ordering::SeqCst);
        let tried = server.messages.load(Ordering::SeqCst);
        // Past the retry's first pause (1 s), by as much again.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            server.messages.load(Ordering::SeqCst),
            tried,
            "a paused session sends nothing"
        );

        handle.send(MatrixCmd::ResumeSync);
        tokio::time::timeout(Duration::from_secs(15), async {
            while server.messages.load(Ordering::SeqCst) == tried {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the message goes out once the tab is back");

        handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(10), drain).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The server turns the refresh token down as used before (403 `M_FORBIDDEN`, as
    /// Synapse and Tuwunel say it; seen with a profile put back from an older copy,
    /// GitHub issue 8): the login form comes, for this device and with its store kept,
    /// and a login goes on with both. It stayed "offline" for ever.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresh_token_used_before_asks_to_log_in_again_on_this_device() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        server.refuse_refresh.store(true, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("matrix-rat-used-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "usedrefresh".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let synced = async |events: &mut crate::matrix::MatrixEventRx| {
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                        MatrixEvent::Sync(SyncStatus::Synced) => return,
                        _ => {}
                    }
                }
            })
            .await
            .expect("no sync");
        };
        synced(&mut events).await;

        // The access token runs out; the refresh after it is refused.
        server.expire_soft.store(true, Ordering::SeqCst);
        let target = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedReauth { target, .. } => return target,
                    MatrixEvent::NeedLogin { reason } => {
                        panic!("the device must be kept: {reason:?}")
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("no login was asked for");
        assert_eq!(target.device_id, "SOFTDEV1");
        assert!(paths.store_dir().exists());

        handle.send(MatrixCmd::ReauthPassword {
            password: String::from("pw").into(),
        });
        synced(&mut events).await;
        assert!(!paths.data_dir.join("store.previous.1").exists());

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The server gives new tokens and takes them back at once, while the disk is slow to
    /// take them: the session's end waits for that write. It came after the mark of the
    /// soft logout and wrote over it, so that the next start took the session for a
    /// running one.
    #[tokio::test(flavor = "multi_thread")]
    async fn tokens_still_being_written_do_not_undo_the_mark_of_a_soft_logout() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        server.refuse_refresh.store(true, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("matrix-rat-late-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "latetokens".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("no sync");

        let slow = session::slow_disk::hold(&paths.session_file());
        server.refresh_once.store(true, Ordering::SeqCst);
        server.expire_soft.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(15), slow.begun)
            .await
            .expect("the new tokens are saved")
            .unwrap();
        let mut asked = Box::pin(async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedReauth { .. } => return,
                    MatrixEvent::NeedLogin { reason } => {
                        panic!("the device must be kept: {reason:?}")
                    }
                    _ => {}
                }
            }
        });
        // It does not come before the write is through; if it does, that writes last.
        let early = tokio::time::timeout(Duration::from_secs(2), &mut asked).await;
        slow.release.send(()).unwrap();
        let _ = slow.done.await;
        if early.is_err() {
            tokio::time::timeout(Duration::from_secs(15), &mut asked)
                .await
                .expect("no login was asked for");
        }
        drop(asked);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        assert_eq!(saved["soft_logout"], true, "the mark is gone");
        assert!(!saved.to_string().contains("tok_1"), "old tokens are kept");

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The end of a session waits for a write that is under way, and none begins after.
    #[tokio::test]
    async fn no_write_of_tokens_outlasts_its_session() {
        let writes = TokenWrites::default();
        let turn = writes.turn().await.unwrap();
        let mut end = Box::pin(writes.end());
        let waits = tokio::time::timeout(Duration::from_millis(50), &mut end).await;
        assert!(waits.is_err());
        drop(turn);
        end.await;
        assert!(writes.turn().await.is_none());
    }

    /// The app has to tell the two apart: after a login the first lists of rooms are parts
    /// of the whole, and at a start with a saved session the first one is whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_is_told_before_its_session_and_a_saved_session_comes_without_one() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let root =
            std::env::temp_dir().join(format!("matrix-rat-new-login-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "newlogin".into(),
        };
        paths.create_dirs().unwrap();
        // What came until the session was synced, as far as it says how that began.
        let begun = async |events: &mut crate::matrix::MatrixEventRx| {
            let mut seen = Vec::new();
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                        MatrixEvent::NewLogin => seen.push("login"),
                        MatrixEvent::LoggedIn { .. } => seen.push("session"),
                        MatrixEvent::Sync(SyncStatus::Synced) => return,
                        _ => {}
                    }
                }
            })
            .await
            .expect("no sync");
            seen
        };

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        assert_eq!(begun(&mut events).await, ["login", "session"]);
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert_eq!(begun(&mut events).await, ["session"]);

        // A login again to the same session is one, too.
        server.expire_soft.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(15), async {
            while !matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::NeedReauth { .. }
            ) {}
        })
        .await
        .expect("no login was asked for");
        handle.send(MatrixCmd::ReauthPassword {
            password: String::from("pw").into(),
        });
        assert_eq!(begun(&mut events).await, ["login", "session"]);
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn worker_soft_logout_keeps_device_and_hard_logout_forgets() {
        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-soft-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "softtest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });

        // Wait until first sync completes cleanly.
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for initial sync");

        let pass_before: String = {
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
            v["passphrase"].as_str().unwrap().to_owned()
        };

        // Trigger soft_logout = true from the server.
        server
            .expire_soft
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let reauth_target = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedReauth { target, .. } => return target,
                    MatrixEvent::NeedLogin { reason } => {
                        panic!("soft logout must not drop to NeedLogin: {reason:?}");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for NeedReauth");

        assert_eq!(reauth_target.user_id, "@alice:localhost");
        assert_eq!(reauth_target.device_id, "SOFTDEV1");
        assert!(paths.store_dir().exists());
        assert!(!paths.data_dir.join("store.previous.1").exists());

        // Shutdown before inspecting the encrypted store directly so SQLite locks close,
        // then start a fresh worker to also verify soft_logout survives restart.
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}

        let key_before = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
        assert!(!key_before.is_empty());

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        match tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            MatrixEvent::NeedReauth { target, .. } => {
                assert_eq!(target.device_id, "SOFTDEV1");
            }
            other => panic!("expected NeedReauth on restart, got {other:?}"),
        }

        handle.send(MatrixCmd::ReauthPassword {
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::ActionFailed(e) => panic!("unexpected ActionFailed: {e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for re-auth sync");
        assert!(!paths.data_dir.join("store.previous.1").exists());

        // Shutdown and verify the encrypted Olm identity key survived intact.
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let key_after = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
        assert_eq!(key_before, key_after);

        // Hard logout (`soft_logout: false`): restore old expired tok_1 behavior? Simply run a new
        // worker with expire_hard on tok_1 -> verify NeedLogin & deleted session.json.
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A logout closes the session's stores before it deletes them (`end_session`):
    /// once it is done no file of the store is open here, not even a deleted one that
    /// could still be written to or made again by its name, and the store is gone.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_logout_closes_the_stores_before_it_deletes_them() {
        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-logout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "logouttest".into(),
        };
        paths.create_dirs().unwrap();
        // As the system names it, also once it is deleted.
        let store = std::fs::canonicalize(&paths.data_dir)
            .unwrap()
            .join("store");
        if session::store_open_below(store.clone()).await.is_none() {
            eprintln!("skipped: without /proc what is open cannot be told");
            return;
        }

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for the first sync");
        assert_eq!(session::store_open_below(store.clone()).await, Some(true));

        handle.send(MatrixCmd::Logout);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoggedOut => return,
                    MatrixEvent::Error(e) => panic!("{e}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for the logout");
        assert_eq!(session::store_open_below(store.clone()).await, Some(false));
        assert!(!paths.store_dir().exists());

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn worker_hard_logout_ends_the_session_and_device_mismatch_sets_the_store_aside() {
        // Part 1: hard logout (soft_logout = false) marks session.json ended and emits NeedLogin.
        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-hard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "hardtest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if matches!(
                    events.recv().await,
                    Some(MatrixEvent::Sync(SyncStatus::Synced))
                ) {
                    return;
                }
            }
        })
        .await
        .unwrap();
        assert!(paths.session_file().exists());

        server
            .expire_hard
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedLogin { reason } => {
                        assert!(reason.unwrap_or_default().contains("expired"));
                        return;
                    }
                    MatrixEvent::NeedReauth { .. } => {
                        panic!("hard logout must not emit NeedReauth");
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        // The session file stays, marked ended, with the passphrase of the store it
        // opens: the next login sets both aside together.
        let ended: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        assert_eq!(ended["auth"]["kind"], "ended");
        assert!(ended["passphrase"].as_str().is_some_and(|p| !p.is_empty()));
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);

        // Part 2: soft logout where server returns a DIFFERENT device_id on re-auth sets old store aside.
        let server2 = MockMatrixServer::start(true).await;
        let root2 =
            std::env::temp_dir().join(format!("matrix-rat-mismatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root2);
        let paths2 = Paths {
            config_dir: root2.join("config"),
            data_dir: root2.join("data"),
            log_dir: root2.join("log"),
            runtime_dir: root2.join("run"),
            profile: "mismatchtest".into(),
        };
        paths2.create_dirs().unwrap();

        let (handle2, mut events2) =
            spawn_with(paths2.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle2.send(MatrixCmd::LoginPassword {
            homeserver: server2.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if matches!(
                    events2.recv().await,
                    Some(MatrixEvent::Sync(SyncStatus::Synced))
                ) {
                    return;
                }
            }
        })
        .await
        .unwrap();

        server2
            .expire_soft
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if matches!(events2.recv().await, Some(MatrixEvent::NeedReauth { .. })) {
                    return;
                }
            }
        })
        .await
        .unwrap();

        handle2.send(MatrixCmd::ReauthPassword {
            password: String::from("pw").into(),
        });
        let mut saw_notice = false;
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events2.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(msg) if msg.contains("new device ID") => {
                        saw_notice = true;
                    }
                    MatrixEvent::Sync(SyncStatus::Synced) if saw_notice => return,
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert!(paths2.data_dir.join("store.previous.1/store").exists());
        assert!(
            paths2
                .data_dir
                .join("store.previous.1/session.json")
                .exists()
        );
        handle2.send(MatrixCmd::Shutdown);
        while events2.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root2);
    }

    /// Verifies against a real local homeserver (`scripts/dev-homeserver.sh` / continuwuity)
    /// that re-authenticating with the saved `device_id` keeps both the device ID and the
    /// encrypted SQLite Olm store's identity key intact. (Note: continuwuity itself does not emit
    /// `soft_logout: true` on `/logout`, so soft logout detection is covered by `worker_soft_logout_*`).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn soft_logout_reauth_preserves_device_id_and_crypto_keys() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let reg_token =
            std::env::var("MATRIX_RAT_REG_TOKEN").unwrap_or_else(|_| "devtoken".to_owned());
        let root = std::env::temp_dir().join(format!("matrix-rat-e2e-soft-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "e2e-soft".into(),
        };
        paths.create_dirs().unwrap();

        // Register a disposable user for this test.
        let username = format!("sess_{}", std::process::id());
        let password = "e2e_session_pass".to_owned();
        {
            use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
            use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

            let reg_client = matrix_sdk::Client::builder()
                .homeserver_url(&homeserver)
                .build()
                .await
                .unwrap();
            let mut request = RegisterRequest::new();
            request.username = Some(username.clone());
            request.password = Some(password.clone());
            request.inhibit_login = true;
            match reg_client.matrix_auth().register(request.clone()).await {
                Ok(_) => {}
                Err(err) => {
                    let session = err
                        .as_uiaa_response()
                        .expect("registration UIAA response")
                        .session
                        .clone();
                    let mut auth = RegistrationToken::new(reg_token);
                    auth.session = session;
                    request.auth = Some(AuthData::RegistrationToken(auth));
                    reg_client.matrix_auth().register(request).await.unwrap();
                }
            }
        }

        let active = session::login_password(
            &paths,
            &homeserver,
            &username,
            &password,
            &WorkerOptions::agent(SecretStoreMode::File),
        )
        .await
        .unwrap();
        let orig_device = active.target.device_id.clone();
        let orig_key = active.client.encryption().ed25519_key().await.unwrap();
        assert!(active.target.user_id.starts_with(&format!("@{username}:")));

        // Server invalidates the old access token via /logout and we record soft-logout state.
        active.client.logout().await.unwrap();
        session::mark_soft_logout(&paths, &active).await.unwrap();
        session::close(&paths, active).await;

        let session::RestoreOutcome::NeedReauth {
            target,
            passphrase,
            in_keyring,
            keyring_profile,
            ..
        } = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await
        else {
            panic!("expected NeedReauth");
        };
        assert_eq!(target.device_id, orig_device);

        let reauth = session::reauth_password(
            &paths,
            &target,
            &password,
            &passphrase,
            in_keyring,
            keyring_profile.as_deref(),
            &WorkerOptions::agent(SecretStoreMode::File),
        )
        .await
        .unwrap();
        assert!(reauth.kept_device);
        assert_eq!(reauth.session.target.device_id, orig_device);
        assert!(!paths.data_dir.join("store.previous.1").exists());
        let reauth_key = reauth
            .session
            .client
            .encryption()
            .ed25519_key()
            .await
            .unwrap();
        assert_eq!(orig_key, reauth_key);

        // As the worker logs out: the stores are closed before they are deleted, and
        // nothing is made again in their place.
        reauth.session.client.logout().await.unwrap();
        session::close(&paths, reauth.session).await;
        session::clear(&paths, Some(&target)).await;
        assert!(!paths.store_dir().exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What this crate logs on this thread while it lives.
    fn thread_log() -> crate::logging::ThreadLog {
        crate::logging::ThreadLog::start("off,matrix_rat_engine=info")
    }

    /// The line `stop_sync` logs when it told the room list's loop again.
    const TOLD_AGAIN: &str = "the sync's stop had not ended the room list's loop; told it again";

    /// A sync service, logged in at the mock server, which holds its sync requests: a
    /// request stays open until its loop ends, and a loop that runs on waits there (it
    /// neither fails nor spins).
    async fn held_sync_service() -> (MockMatrixServer, SyncService) {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let client = matrix_sdk::Client::builder()
            .homeserver_url(&server.base_url)
            .build()
            .await
            .unwrap();
        client
            .matrix_auth()
            .login_username("alice", "pw")
            .send()
            .await
            .unwrap();
        let sync = SyncService::builder(client).build().await.unwrap();
        server.hold_sync.store(true, Ordering::SeqCst);
        (server, sync)
    }

    /// Starts the sync and has `stop_sync` stop it at once, `rounds` times: each stop ends
    /// both loops, and the server sees their requests closed. `as_if_long_started` tells
    /// `stop_sync` the start was a while ago, so that it does not wait.
    async fn stop_right_after_start(
        server: &MockMatrixServer,
        sync: &SyncService,
        rounds: usize,
        as_if_long_started: bool,
    ) {
        use std::sync::atomic::Ordering;

        let started = SyncStarted::now();
        for round in 0..rounds {
            start_sync(sync, &started).await;
            if as_if_long_started {
                let now = crate::time::Instant::now();
                started.set(now.checked_sub(SYNC_STOP_AGAIN).unwrap());
            }
            tokio::time::timeout(Duration::from_secs(10), stop_sync(sync, &started))
                .await
                .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
            assert!(matches!(sync.state().get(), State::Idle), "round {round}");
            tokio::time::timeout(Duration::from_secs(10), async {
                while server.held_syncs.load(Ordering::SeqCst) > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
        }
    }

    /// A stop right after a start waits a moment (see `stop_sync`), in which both loops have
    /// their first turn, and ends both.
    #[tokio::test]
    async fn a_sync_stopped_right_after_its_start_stops_on_one_thread() {
        let (server, sync) = held_sync_service().await;
        stop_right_after_start(&server, &sync, 3, false).await;
    }

    /// The same on many threads, where a task can wait for its first turn in a slot that
    /// only its own thread takes from: the moment's wait gives the encryption loop its turn
    /// before the SDK stops it (no one can tell it again).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sync_stopped_right_after_its_start_stops_on_many_threads() {
        let (server, sync) = held_sync_service().await;
        stop_right_after_start(&server, &sync, 3, false).await;
    }

    /// Stopped at once after a start, the SDK's own stop is lost on the room list's loop,
    /// which syncs on while the stop waits for it: told again, it ends, and the log says so
    /// once per stop. One thread runs the SDK's tasks in turn, so the stop is lost each time.
    #[tokio::test]
    async fn a_stop_lost_on_the_room_lists_loop_is_told_again() {
        let log = thread_log();
        let (server, sync) = held_sync_service().await;
        stop_right_after_start(&server, &sync, 3, true).await;
        assert_eq!(log.text().matches(TOLD_AGAIN).count(), 3, "{}", log.text());
    }

    /// The watchdog's restart of a stalled sync stops it as every stop of the sync does
    /// (`stop_sync`), and notes its start where the next stop reads it (`start_sync`). With
    /// the SDK's plain stop, a restart right after a start lost the word on the room list's
    /// loop and waited out its bound while that loop synced on; and a pause right after
    /// the restart's start took that start for long ago and did not wait for its loops.
    #[tokio::test]
    async fn the_watchdog_s_restart_stops_the_sync_as_every_stop_does_and_notes_its_start() {
        use std::sync::atomic::Ordering;

        let log = thread_log();
        let (server, sync) = held_sync_service().await;
        let sync = std::sync::Arc::new(sync);
        let started = SyncStarted::now();
        // Right after a start: the room list's loop has had no turn yet.
        start_sync(&sync, &started).await;
        tokio::time::timeout(
            Duration::from_secs(10),
            restart_stalled(sync.clone(), started.clone()),
        )
        .await
        .expect("the restart ends");
        assert!(
            !log.text().contains("timed out after a stall"),
            "{}",
            log.text()
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the restarted sync syncs");

        // As if the last start were a while ago: the restart's own start is noted.
        let a_while_ago = crate::time::Instant::now()
            .checked_sub(Duration::from_secs(10))
            .unwrap();
        started.set(a_while_ago);
        tokio::time::timeout(
            Duration::from_secs(10),
            restart_stalled(sync.clone(), started.clone()),
        )
        .await
        .expect("the second restart ends");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the restart's start was not noted"
        );
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .expect("the sync stops");
    }

    /// A start made by a task of `SyncOpRunner` (a retry's, a resume's, a nudge's) is noted
    /// where the stop reads it, once the runner has ended: the stop right after it waits its
    /// moment and ends both loops.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_off_the_loop_is_noted_for_the_stop_right_after_it() {
        use std::sync::atomic::Ordering;

        let (server, sync) = held_sync_service().await;
        let sync = std::sync::Arc::new(sync);
        let started = SyncStarted::now();
        let long_ago = Duration::from_secs(60);
        for round in 0..3 {
            started.set(crate::time::Instant::now().checked_sub(long_ago).unwrap());
            let mut ops = SyncOpRunner::default();
            let (task_sync, task_started) = (sync.clone(), started.clone());
            ops.enqueue(async move { start_sync(&task_sync, &task_started).await });
            tokio::time::timeout(Duration::from_secs(10), async {
                while !matches!(sync.state().get(), State::Running) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must start"));
            ops.end().await;
            assert!(
                started.elapsed() < long_ago / 2,
                "round {round}: the start must be noted"
            );
            tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
                .await
                .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
            assert!(matches!(sync.state().get(), State::Idle), "round {round}");
            tokio::time::timeout(Duration::from_secs(10), async {
                while server.held_syncs.load(Ordering::SeqCst) > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
        }
    }

    /// `SyncOpRunner::end` returns once its task has ended. A task at work on another
    /// thread finishes that turn first (an abort stops it only where it next waits), and a
    /// start it makes in it must come before a stop reads when the sync last started.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ended_sync_op_runner_returns_once_its_task_has_ended() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let at_work = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let mut runner = SyncOpRunner::default();
        let (task_at_work, task_done) = (at_work.clone(), done.clone());
        runner.enqueue(async move {
            task_at_work.store(true, Ordering::SeqCst);
            // A turn that takes a while, with no wait in it that an abort could stop at.
            std::thread::sleep(Duration::from_millis(300));
            task_done.store(true, Ordering::SeqCst);
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !at_work.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the task must run");
        runner.end().await;
        assert!(
            done.load(Ordering::SeqCst),
            "the runner ended while its task was still at work"
        );
    }

    /// S1: a pause's or a fence's stop that never ends (a loop that missed its word) is
    /// waited for `SYNC_PAUSE_STOP_TIMEOUT` at most, with one warning that names only its
    /// kind; then the worker handles the next command, `Shutdown` too. The loop below is the
    /// worker's, cut down to the two commands; on paused time, so the bound passes at once.
    #[tokio::test(start_paused = true)]
    async fn a_pause_whose_stop_never_ends_still_lets_the_worker_shut_down() {
        let log = thread_log();
        let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
        let begun = tokio::time::Instant::now();
        let worker_loop = tokio::spawn(async move {
            let mut handled = Vec::new();
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    MatrixCmd::PauseSync => {
                        stop_for_pause(std::future::pending(), "pause").await;
                        handled.push("pause");
                    }
                    MatrixCmd::Shutdown => {
                        handled.push("shutdown");
                        break;
                    }
                    _ => {}
                }
            }
            handled
        });
        cmd_tx.send(MatrixCmd::PauseSync).unwrap();
        cmd_tx.send(MatrixCmd::Shutdown).unwrap();
        let handled = tokio::time::timeout(SYNC_PAUSE_STOP_TIMEOUT * 4, worker_loop)
            .await
            .expect("the worker must handle Shutdown after a stop that never ends")
            .unwrap();
        assert_eq!(handled, ["pause", "shutdown"]);
        let waited = begun.elapsed();
        assert!(
            waited >= SYNC_PAUSE_STOP_TIMEOUT && waited < SYNC_PAUSE_STOP_TIMEOUT * 2,
            "{waited:?}"
        );
        let text = log.text();
        let warned: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("the sync did not stop in time"))
            .collect();
        assert_eq!(warned.len(), 1, "{text}");
        assert!(
            warned[0].contains("WARN") && warned[0].contains("kind=\"pause\""),
            "{text}"
        );
    }

    /// The stop waits what is left of a moment after the start, for a sync that runs, and
    /// on the terminal only: in the browser (`waits` off, as `STOP_WAITS_AFTER_START` is
    /// there) it stops at once, with no timer a page about to freeze would hold up. The
    /// browser's build itself is not run by the tests; this is its rule, with its switch.
    #[test]
    fn a_stop_waits_a_moment_after_the_start_on_the_terminal_only() {
        let ms = Duration::from_millis;
        assert_eq!(stop_wait(true, true, ms(0)), Some(SYNC_STOP_AGAIN));
        assert_eq!(
            stop_wait(true, true, ms(20)),
            Some(SYNC_STOP_AGAIN - ms(20))
        );
        assert_eq!(stop_wait(true, true, SYNC_STOP_AGAIN), None);
        assert_eq!(stop_wait(true, true, ms(60_000)), None);
        assert_eq!(
            stop_wait(true, false, ms(0)),
            None,
            "a sync that does not run"
        );
        assert_eq!(stop_wait(false, true, ms(0)), None, "the browser");
        assert_eq!(stop_wait(false, true, ms(20)), None, "the browser");
        // The tests run on the terminal's build, where the stop waits.
        const { assert!(STOP_WAITS_AFTER_START) };
    }

    /// A stop cut short (by a timeout, or with the task it ran in) leaves the SDK's
    /// supervisor ending the loops on its own, while the state still says running; the
    /// next stop finds nothing to stop in the SDK and returns at once. `stop_sync` waits
    /// for the state, and tells the room list's loop again meanwhile: here that loop missed
    /// the first word, stopped at once after the start, and syncs on until told again.
    #[tokio::test]
    async fn a_stop_cut_short_is_finished_by_the_next_one() {
        use std::sync::atomic::Ordering;

        let (server, sync) = held_sync_service().await;
        let started = SyncStarted::now();
        for round in 0..3 {
            start_sync(&sync, &started).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(200), sync.stop())
                    .await
                    .is_err(),
                "round {round}: the SDK's stop at once after the start must hang"
            );
            assert!(
                matches!(sync.state().get(), State::Running),
                "round {round}"
            );
            tokio::time::timeout(Duration::from_secs(10), async {
                while server.held_syncs.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("round {round}: its loops must sync on"));
            tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
                .await
                .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
            assert!(matches!(sync.state().get(), State::Idle), "round {round}");
            tokio::time::timeout(Duration::from_secs(10), async {
                while server.held_syncs.load(Ordering::SeqCst) > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
        }
    }

    /// L3: `PauseSync` stops sync requests (the server sees the ones waiting there
    /// closed, and no new one), gates retry timers, and suppresses sync errors until
    /// `ResumeSync` restarts sync cleanly.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_pause_sync_stops_sync_and_suppresses_errors_until_resume() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "pausetest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("initial sync");

        // The worker says nothing once it has paused, and a fixed wait cannot tell a pause
        // still to come from one that did not stop the sync (as when it came right after
        // the start, see `stop_sync`). So the server tells: its sync requests are held
        // open until both of the client's (the room list's and the encryption's) wait
        // there, and only a sync that has stopped closes them.
        let held = || server.held_syncs.load(Ordering::SeqCst);
        server.hold_sync.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(15), async {
            while held() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both syncs wait at the server");
        handle.send(MatrixCmd::PauseSync);
        tokio::time::timeout(Duration::from_secs(15), async {
            while held() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("PauseSync must end both sync requests");

        // Paused: from here every sync request is answered at once, with what the client
        // cannot read. None may come, nor any error or offline churn.
        while events.try_recv().is_ok() {}
        server.bad_sync.store(true, Ordering::SeqCst);
        server.hold_sync.store(false, Ordering::SeqCst);
        let syncs_while_paused_start = server.syncs.load(Ordering::SeqCst);
        let mut paused_events = Vec::new();
        let _ = tokio::time::timeout(Duration::from_millis(1200), async {
            loop {
                let ev = events.recv().await.expect("worker stopped");
                if matches!(
                    ev,
                    MatrixEvent::Sync(SyncStatus::Offline) | MatrixEvent::SyncTrouble(_)
                ) {
                    paused_events.push(ev);
                }
            }
        })
        .await;
        let syncs_during_pause = server.syncs.load(Ordering::SeqCst) - syncs_while_paused_start;
        assert_eq!(syncs_during_pause, 0, "no /sync may run while paused");
        assert!(
            paused_events.is_empty(),
            "no error or offline churn while paused: {paused_events:?}"
        );

        // Server recovers; ResumeSync restarts sync and receives new /sync responses.
        server.bad_sync.store(false, Ordering::SeqCst);
        let syncs_before_resume = server.syncs.load(Ordering::SeqCst);
        handle.send(MatrixCmd::ResumeSync);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if server.syncs.load(Ordering::SeqCst) > syncs_before_resume {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("ResumeSync must restart /sync");

        handle.send(MatrixCmd::Shutdown);
        handle.stopped().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// How `serve` runs on a configuration whose value for the metadata of pictures is not
    /// understood, beside another such key: it removes it, and the log says so without the
    /// values.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn serve_removes_picture_metadata_where_the_value_is_not_understood() {
        use crate::agent::serve::worker_options;
        use crate::config::Config;

        let options = |source: &str| {
            let config = Config::parse(source).unwrap();
            let log = thread_log();
            (worker_options(&config), log.text())
        };
        let (wrong, log) = options("remove_picture_metadata = \"yes\"\nmouse = \"maybe\"");
        assert_eq!(
            wrong,
            WorkerOptions::serve(Config::default().secret_store, Metadata::Remove)
        );
        assert!(
            log.contains("but `remove_picture_metadata` counts as on") && log.contains("`mouse`"),
            "{log}"
        );
        assert!(!log.contains("yes") && !log.contains("maybe"), "{log}");
        for (source, metadata) in [
            ("remove_picture_metadata = true", Metadata::Remove),
            ("remove_picture_metadata = false", Metadata::Keep),
            ("", Metadata::Keep),
        ] {
            let (right, log) = options(source);
            assert_eq!(right.metadata, metadata, "{source}");
            assert!(log.is_empty(), "{log}");
        }
    }

    /// `serve`'s worker holds the clients of the agent channel to the setting it was
    /// started with: a picture that cannot be cleaned does not go, whatever it is called,
    /// and the client hears why; no command of its says otherwise.
    #[cfg(not(target_family = "wasm"))]
    #[tokio::test(flavor = "multi_thread")]
    async fn serve_holds_its_clients_to_the_picture_metadata_setting() {
        use crate::picture_metadata::tests::heic;

        let server = MockMatrixServer::start_with_room(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-metadata-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "metadatatest".into(),
        };
        paths.create_dirs().unwrap();
        let options = WorkerOptions::serve(SecretStoreMode::File, Metadata::Remove);
        assert_eq!(
            WorkerOptions::serve(SecretStoreMode::File, Metadata::Keep),
            WorkerOptions::agent(SecretStoreMode::File)
        );
        let (handle, mut events) = spawn_with(paths.clone(), options);
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let refused = tokio::time::timeout(Duration::from_secs(30), async {
            let (mut synced, mut saw_room, mut asked) = (false, false, false);
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                    MatrixEvent::Rooms(rooms) => {
                        saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                    }
                    MatrixEvent::Agent(AgentEvent::Sent { result, .. }) => return result,
                    _ => {}
                }
                if synced && saw_room && !asked {
                    asked = true;
                    let places = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
                    handle.send(MatrixCmd::Agent(AgentCmd::Upload {
                        request: 1,
                        room_id: "!room:localhost".into(),
                        file: Box::new(agent::FileToSend {
                            name: "notes.txt".into(),
                            bytes: heic(),
                            signature: None,
                            caption: None,
                            reply_to: None,
                            key: None,
                            place: places.try_acquire_owned().unwrap(),
                        }),
                    }));
                }
            }
        })
        .await
        .expect("an answer");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
        let why = refused.unwrap_err();
        assert!(why.contains("only without their metadata"), "{why}");
    }

    /// H1: once write-fenced and paused, neither `expire_hard`, `expire_soft`, queued
    /// `SaveDraft`, nor `Abandon` may overwrite or delete the shared session file.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_pause_and_abandon_never_writes_session_or_marks_logout() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start_with_room(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-abandon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "abandontest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut synced = false;
            let mut saw_room = false;
            while !(synced && saw_room) {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().any(|r| r.id == "!room:localhost") =>
                    {
                        saw_room = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("initial sync with room");

        // Save a baseline draft before freezing and fence behind a synchronous command reply
        // so we know the baseline draft is persisted in the encrypted state store.
        handle.send(MatrixCmd::SaveDraft {
            room_id: "!room:localhost".to_owned(),
            text: "kept before freeze".to_owned(),
            below_stored: false,
            tell: false,
        });
        handle.send(MatrixCmd::Paginate {
            room_id: "!none:localhost".to_owned(),
            generation: 1,
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if matches!(
                    events.recv().await.expect("worker stopped"),
                    MatrixEvent::Paginated { generation: 1, .. }
                ) {
                    return;
                }
            }
        })
        .await
        .expect("baseline SaveDraft flushed");

        // Arm write fence synchronously and pause sync (simulating `freeze`).
        handle.arm_write_fence();
        handle.send(MatrixCmd::PauseSync);
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Simulate Tab B taking over and writing fresh rotated tokens to the session file.
        let mut tab_b_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        tab_b_json["access_token"] = serde_json::Value::String("tok_tab_b_fresh".to_owned());
        tab_b_json["refresh_token"] = serde_json::Value::String("ref_tab_b_fresh".to_owned());
        let expected_bytes = serde_json::to_vec_pretty(&tab_b_json).unwrap();
        std::fs::write(paths.session_file(), &expected_bytes).unwrap();

        // Simulate Tab A's old token expiring + a late SaveDraft + ResumeSync while still
        // fenced, then Abandon (taken over while frozen).
        server.expire_hard.store(true, Ordering::SeqCst);
        handle.send(MatrixCmd::SaveDraft {
            room_id: "!room:localhost".to_owned(),
            text: "late fenced draft".to_owned(),
            below_stored: false,
            tell: false,
        });
        handle.send(MatrixCmd::ResumeSync);
        tokio::time::sleep(Duration::from_millis(200)).await;
        handle.abandon();
        tokio::time::timeout(Duration::from_secs(10), handle.stopped())
            .await
            .expect("worker stops promptly on Abandon");

        // The session file written by Tab B must remain byte-identical (neither overwritten
        // by Tab A's old tokens nor deleted by expire_hard).
        let actual_bytes = std::fs::read(paths.session_file()).expect("session file must stay");
        assert_eq!(
            actual_bytes, expected_bytes,
            "fenced + abandoned worker must never touch session file"
        );

        // Reopen the store locally and verify the buffered SaveDraft never ran after Abandon
        // (the pre-freeze baseline draft is still intact).
        let restored = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await;
        let client = match restored {
            session::RestoreOutcome::Restored(active)
            | session::RestoreOutcome::Running {
                session: active, ..
            } => active.client,
            _ => panic!("expected restored session to inspect draft store"),
        };
        let room = client
            .get_room(matrix_sdk::ruma::room_id!("!room:localhost"))
            .expect("room present in state store");
        let stored_draft = drafts::load(&room, None).await.expect("load stored draft");
        assert_eq!(
            stored_draft, "kept before freeze",
            "buffered SaveDraft must never execute after Abandon"
        );
        drop(client);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A session of the real worker with a pusher on its server, which a logout has removed
    /// first. The server keeps back its answer to that until [`Self::answer_the_removal`].
    struct WithPusher {
        server: super::spaces::fake::Server,
        removal: std::sync::Arc<tokio::sync::Semaphore>,
        root: std::path::PathBuf,
        paths: Paths,
        /// The session file as the login left it.
        saved: Vec<u8>,
        handle: MatrixHandle,
        events: MatrixEventRx,
    }

    impl WithPusher {
        async fn start(name: &str) -> Self {
            use super::spaces::fake;
            use crate::push::{Gateway, Subscription};
            use base64::Engine as _;
            use base64::engine::general_purpose::URL_SAFE_NO_PAD;
            use serde_json::json;

            let removal = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
            let sync = fake::syncing(|answer| (answer == 0).then(|| json!({})));
            let server = fake::Server::answering(
                json!({}),
                Box::new({
                    let removal = removal.clone();
                    move |request| {
                        if removes_a_pusher(request) {
                            return Some(fake::Reply::Held(removal.clone(), "{}".to_owned()));
                        }
                        sync(request)
                    }
                }),
            )
            .await;
            let root = std::env::temp_dir()
                .join(format!("matrix-rat-logout-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let paths = Paths {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
                log_dir: root.join("log"),
                runtime_dir: root.join("run"),
                profile: "logoutpusher".into(),
            };
            paths.create_dirs().unwrap();
            let (handle, events) =
                spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
            handle.send(MatrixCmd::LoginPassword {
                homeserver: server.url.clone(),
                username: "alice".into(),
                password: String::from("pw").into(),
            });
            let mut session = Self {
                server,
                removal,
                root,
                paths,
                saved: Vec::new(),
                handle,
                events,
            };
            session
                .until("the first sync", |event| {
                    matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
                })
                .await;
            let mut key = [5u8; crate::push::KEY_LEN];
            key[0] = 4;
            let key = URL_SAFE_NO_PAD.encode(key);
            let gateway = "https://gateway.example.org/_matrix/push/v1/notify";
            let endpoint = "https://push.example.org/send/1";
            session.handle.send(MatrixCmd::Push(PushCmd::Register {
                request: 1,
                gateway: Gateway::for_test(gateway, &key),
                subscription: Subscription::for_test(
                    endpoint,
                    &key,
                    &URL_SAFE_NO_PAD.encode([6u8; 16]),
                ),
                lang: "en".into(),
            }));
            session
                .until("the pusher", |event| {
                    matches!(
                        event,
                        MatrixEvent::Push(PushEvent::Registered { result: Ok(()), .. })
                    )
                })
                .await;
            session.saved = std::fs::read(session.paths.session_file()).unwrap();
            session
        }

        async fn until(&mut self, what: &str, wanted: impl Fn(&MatrixEvent) -> bool) {
            let seen = async {
                loop {
                    let event = self.events.recv().await.expect("worker stopped");
                    if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = &event {
                        panic!("{e}");
                    }
                    if wanted(&event) {
                        return;
                    }
                }
            };
            let seen = tokio::time::timeout(Duration::from_secs(15), seen).await;
            seen.unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        }

        /// The user logs out: until the server is asked to remove the pusher.
        async fn log_out(&self) {
            self.handle.send(MatrixCmd::Logout);
            let asked = async {
                while !self.server.requests().iter().any(removes_a_pusher) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let asked = tokio::time::timeout(Duration::from_secs(5), asked).await;
            asked.expect("the pusher is removed first");
        }

        fn answer_the_removal(&self) {
            self.removal.add_permits(1);
        }

        /// How often the server was asked for something at an address that ends with `end`.
        fn asked(&self, end: &str) -> usize {
            let requests = self.server.requests();
            requests.iter().filter(|r| r.path.ends_with(end)).count()
        }

        /// Another tab has the session: this one's worker ends, and has neither logged the
        /// device out nor touched what is saved.
        async fn assert_left_alone(mut self) {
            let stopped =
                tokio::time::timeout(Duration::from_secs(10), self.handle.stopped()).await;
            assert_eq!(self.asked("/logout"), 0, "the device of the other tab");
            stopped.expect("the worker ends");
            let mut told = Vec::new();
            while let Some(event) = self.events.recv().await {
                told.push(event);
            }
            let logged_out = |event: &MatrixEvent| matches!(event, MatrixEvent::LoggedOut);
            assert!(!told.iter().any(logged_out), "{told:?}");
            let saved = std::fs::read(self.paths.session_file()).expect("the session file");
            assert!(saved == self.saved, "the session file is as it was");
            assert!(self.paths.store_dir().exists());
            let _ = std::fs::remove_dir_all(&self.root);
        }

        /// The logout goes through: at the server, and then here.
        async fn assert_logged_out(mut self) {
            self.until("the logout", |event| {
                matches!(event, MatrixEvent::LoggedOut)
            })
            .await;
            assert_eq!(self.asked("/logout"), 1);
            assert!(!self.paths.session_file().exists());
            assert!(!self.paths.store_dir().exists());
            self.handle.send(MatrixCmd::Shutdown);
            while self.events.recv().await.is_some() {}
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn removes_a_pusher(request: &super::spaces::fake::Request) -> bool {
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
        request.path.ends_with("/pushers/set") && body["kind"].is_null()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_logout_removes_the_pusher_and_then_the_device() {
        let session = WithPusher::start("plain").await;
        session.log_out().await;
        assert_eq!(session.asked("/logout"), 0, "the pusher first");
        session.answer_the_removal();
        session.assert_logged_out().await;
    }

    /// Another tab took the session over while the logout waited for the pusher to go.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_logout_ends_when_another_tab_takes_the_session_over() {
        let session = WithPusher::start("abandoned").await;
        session.log_out().await;
        session.handle.abandon();
        session.answer_the_removal();
        session.assert_left_alone().await;
    }

    /// The page is frozen while the logout waits for the pusher to go. Only when it runs again
    /// is it known whether another tab took the session over meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_logout_of_a_frozen_page_waits_until_the_session_is_known_to_be_its_own() {
        for taken in [true, false] {
            let session = WithPusher::start(if taken { "taken" } else { "kept" }).await;
            session.log_out().await;
            session.handle.arm_write_fence();
            session.handle.send(MatrixCmd::PauseSync);
            session.answer_the_removal();
            tokio::time::sleep(Duration::from_millis(500)).await;
            let syncs = session.asked("/sync");
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(session.asked("/logout"), 0, "nobody knows yet");
            assert_eq!(session.asked("/sync"), syncs, "a frozen page does not sync");
            if taken {
                session.handle.abandon();
                session.assert_left_alone().await;
            } else {
                session.handle.disarm_write_fence();
                session.handle.send(MatrixCmd::ResumeSync);
                session.assert_logged_out().await;
            }
        }
    }

    /// The page is frozen while the session's work ends, after the wait for the pusher: the
    /// server is asked for the logout only once the session is known to be this page's.
    #[tokio::test]
    async fn the_server_is_asked_for_a_logout_only_while_the_session_is_this_pages() {
        for taken in [true, false] {
            let root = std::env::temp_dir().join(format!(
                "matrix-rat-logout-fenced-{taken}-{}",
                std::process::id()
            ));
            let (server, paths, active) = an_indexed_session(&root).await;
            let (commands, received) = unbounded_channel();
            let (events, _heard) = crate::matrix::matrix_event_channel();
            let fenced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let mut worker = Worker {
                paths: paths.clone(),
                options: WorkerOptions::app(SecretStoreMode::File, false),
                commands: received,
                events,
                fenced: fenced.clone(),
                fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
                fence_is_up: tokio::sync::watch::Sender::new(false),
                ended: Ended::default(),
                client_slot: ActiveClientSlot::default(),
            };
            let asked = || {
                let requests = server.requests();
                requests.iter().any(|r| r.path.ends_with("/logout"))
            };
            let mut pending = None;
            let on = {
                let logout = worker.log_out(active, &mut pending);
                tokio::pin!(logout);
                let early = tokio::time::timeout(Duration::from_millis(500), &mut logout).await;
                assert!(!asked(), "nobody knows yet");
                assert!(early.is_err(), "it waits");
                if taken {
                    commands.send(MatrixCmd::Abandon).unwrap();
                } else {
                    fenced.store(false, std::sync::atomic::Ordering::SeqCst);
                    commands.send(MatrixCmd::ResumeSync).unwrap();
                }
                logout.await
            };
            assert_eq!(
                on, !taken,
                "the worker goes on to the login screen, or ends"
            );
            assert_eq!(asked(), !taken);
            assert_eq!(pending.is_some(), !taken);
            assert_eq!(paths.store_dir().exists(), taken);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// Commands arriving while fenced/paused for a plain freeze without takeover are
    /// deferred until `ResumeSync` instead of being silently dropped.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_buffers_commands_during_plain_freeze_and_delivers_on_resume() {
        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-bufcmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "bufcmdtest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("initial sync");

        // Drain any queued startup events.
        while events.try_recv().is_ok() {}

        // Freeze: arm write fence and pause sync.
        handle.arm_write_fence();
        handle.send(MatrixCmd::PauseSync);
        tokio::time::sleep(Duration::from_millis(250)).await;

        // Send a command with an observable worker reply (`MeasureStores`) while frozen:
        // it must stay buffered (not run while fenced) and execute once resumed.
        handle.send(MatrixCmd::MeasureStores { generation: 42 });
        let ran_while_frozen = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::DoctorStoreSizes { generation: 42, .. }) => return true,
                    Some(_) => {}
                    None => return false,
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(
            !ran_while_frozen,
            "command must not run while worker is fenced/paused"
        );

        // Plain resume without takeover: disarm fence and resume sync -> buffered command runs.
        handle.disarm_write_fence();
        handle.send(MatrixCmd::ResumeSync);
        let delivered = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if matches!(
                    events.recv().await.expect("worker stopped"),
                    MatrixEvent::DoctorStoreSizes { generation: 42, .. }
                ) {
                    return true;
                }
            }
        })
        .await
        .expect("buffered command must be delivered after ResumeSync");
        assert!(delivered);

        handle.send(MatrixCmd::Shutdown);
        handle.stopped().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A page is frozen while a message is on its way, whose answer says that the access
    /// token ran out: the new tokens come while the fence is up, and nothing of them is
    /// written. They are written as soon as the fence is down, not at a later try, and also
    /// where the worker does not come to its next command (its stop of the sync hangs): the
    /// page may load again before it does.
    #[tokio::test(flavor = "multi_thread")]
    async fn tokens_refreshed_while_the_page_is_frozen_are_saved_once_the_fence_is_down() {
        use std::sync::atomic::Ordering;

        let server = MockMatrixServer::start_with_room(false).await;
        // Logins get a refresh token, and one refresh is answered with new tokens.
        server.refuse_refresh.store(true, Ordering::SeqCst);
        server.refresh_once.store(true, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("matrix-rat-frozen-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "frozenrefresh".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            let (mut synced, mut saw_room) = (false, false);
            while !(synced && saw_room) {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                    MatrixEvent::Rooms(rooms) => {
                        saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("initial sync with room");
        let saved = || std::fs::read_to_string(paths.session_file()).unwrap();
        assert!(saved().contains("\"ref_1\""), "the login's refresh token");

        // A message is on its way when the page is frozen.
        server.expire_send.store(true, Ordering::SeqCst);
        handle.send(MatrixCmd::Send {
            send: 1,
            room_id: "!room:localhost".to_owned(),
            message: crate::format::parse("hello"),
            reply_to: None,
        });
        let until = async |what: &str, most: Duration, done: &dyn Fn() -> bool| {
            tokio::time::timeout(most, async {
                while !done() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{what}"));
        };
        let sent = || server.messages.load(Ordering::SeqCst);
        let while_waiting = Duration::from_secs(15);
        until("the message is on its way", while_waiting, &|| sent() == 1).await;
        handle.arm_write_fence();
        handle.send(MatrixCmd::PauseSync);
        tokio::time::sleep(Duration::from_millis(250)).await;

        // Its answer brings new tokens, with which it goes again.
        server.let_send_go.notify_one();
        until("sent again, with new tokens", while_waiting, &|| {
            sent() == 2
        })
        .await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            saved().contains("\"ref_1\""),
            "nothing is written while the fence is up"
        );

        // Well before a failed save would be tried again (`TOKENS_RETRY`), and with no
        // command for the worker, which is how it looks to one that is held up.
        handle.disarm_write_fence();
        until("the new tokens are saved", TOKENS_RETRY / 3, &|| {
            saved().contains("\"ref_1_again\"")
        })
        .await;

        handle.send(MatrixCmd::ResumeSync);
        handle.send(MatrixCmd::Shutdown);
        while let Some(event) = events.recv().await {
            assert!(
                !matches!(event, MatrixEvent::SessionSaved(false)),
                "a save put off by the fence is no failed one"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A burst past the 32-command freeze buffer refuses the 33rd command with an explicit
    /// failure notice instead of silently dropping the oldest buffered command, and delivers
    /// the first 32 commands in FIFO order once resumed.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_refuses_overflow_command_while_frozen_and_preserves_first_32_in_order() {
        let server = MockMatrixServer::start(false).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-bufcap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "bufcaptest".into(),
        };
        paths.create_dirs().unwrap();

        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        assert!(matches!(
            events.recv().await.unwrap(),
            MatrixEvent::NeedLogin { .. }
        ));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.base_url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("initial sync");

        while events.try_recv().is_ok() {}

        handle.arm_write_fence();
        handle.send(MatrixCmd::PauseSync);
        tokio::time::sleep(Duration::from_millis(250)).await;

        // Send 33 commands while frozen: first 32 buffer; 33rd must be refused immediately.
        for generation in 1..=33u64 {
            handle.send(MatrixCmd::Paginate {
                room_id: "!none:localhost".to_owned(),
                generation,
            });
        }
        let refusal = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(msg) => return msg,
                    MatrixEvent::Paginated { generation, .. } => {
                        panic!("command {generation} ran while worker was paused");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("33rd command must receive a refusal event while paused");
        assert!(
            refusal.contains("paused"),
            "unexpected refusal wording: {refusal}"
        );
        // What the app says of big uploads past the cap is dropped without a word: it
        // says it again on resume. Before, each was refused with "The Matrix side is
        // paused", for nothing the user did (the next loop panics on that).
        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Waiting {
            room_id: "!none:localhost".to_owned(),
            files: Vec::new(),
        }));
        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Forget {
            uploads: vec![1],
        }));
        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }));
        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Told));
        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Keep {
            uploads: Vec::new(),
        }));
        // A message and files past the cap go back to their conversation, as not sent.
        // Before, they were refused like any command, and never answered: their text
        // and files were neither sent nor given back.
        handle.send(MatrixCmd::Send {
            send: 7,
            room_id: "!none:localhost".to_owned(),
            message: crate::format::parse("hello"),
            reply_to: None,
        });
        handle.send(MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 8,
            room_id: "!none:localhost".to_owned(),
            files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        });
        let not_sent = tokio::time::timeout(Duration::from_secs(5), async {
            let mut answered = Vec::new();
            while answered.len() < 2 {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::TextNotSent { send, reason }
                    | MatrixEvent::FilesNotSent { send, reason } => {
                        assert_eq!(reason, "Could not send: this tab is paused");
                        answered.push(send);
                    }
                    MatrixEvent::ActionFailed(msg) => panic!("refused, not answered: {msg}"),
                    _ => {}
                }
            }
            answered
        })
        .await
        .expect("a message and files past the cap are answered");
        assert_eq!(not_sent, [7, 8]);

        // Resume: the first 32 commands must execute in exact FIFO order (1..=32), never 33.
        handle.disarm_write_fence();
        handle.send(MatrixCmd::ResumeSync);
        let delivered = tokio::time::timeout(Duration::from_secs(10), async {
            let mut order = Vec::with_capacity(32);
            while order.len() < 32 {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Paginated { generation, .. } => order.push(generation),
                    MatrixEvent::ActionFailed(err) => {
                        panic!("unexpected extra ActionFailed after resume: {err}");
                    }
                    _ => {}
                }
            }
            order
        })
        .await
        .expect("all 32 buffered commands must arrive after resume");
        let expected: Vec<u64> = (1..=32).collect();
        assert_eq!(delivered, expected);

        // Confirm command 33 does not sneak through afterwards.
        let extra_33 = tokio::time::timeout(Duration::from_millis(250), async {
            loop {
                if matches!(
                    events.recv().await,
                    Some(MatrixEvent::Paginated { generation: 33, .. })
                ) {
                    return true;
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(!extra_33, "refused 33rd command must never execute");

        handle.send(MatrixCmd::Shutdown);
        handle.stopped().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supervise_spawned_worker` records a crash note, emits `MatrixEvent::WorkerCrashed`,
    /// and closes `events` when the worker task panics — and stays silent on clean `Ok(())`.
    #[tokio::test]
    async fn supervise_spawned_worker_emits_worker_crashed_only_on_panic() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // 1. Panicking inner task -> record_panic called + WorkerCrashed + channel closes.
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let recorded = Arc::new(AtomicBool::new(false));
        let recorded_flag = Arc::clone(&recorded);
        let worker_events = events_tx.clone();
        let inner = rt::spawn(async move {
            let _hold = worker_events;
            panic!("synthetic worker panic");
        });
        let nowhere = std::env::temp_dir().join("matrix-rat-supervise-no-store");
        supervise_spawned_worker(
            inner,
            events_tx,
            session::until_closed(&nowhere),
            move || {
                recorded_flag.store(true, Ordering::SeqCst);
            },
        )
        .await;
        assert!(recorded.load(Ordering::SeqCst), "panic must be recorded");
        assert!(matches!(
            events_rx.recv().await,
            Some(MatrixEvent::WorkerCrashed)
        ));
        assert!(
            events_rx.recv().await.is_none(),
            "event channel must close right after WorkerCrashed"
        );

        // 2. Clean Ok(()) exit -> record_panic NOT called, NO WorkerCrashed, channel closes.
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let recorded = Arc::new(AtomicBool::new(false));
        let recorded_flag = Arc::clone(&recorded);
        let worker_events = events_tx.clone();
        let inner = rt::spawn(async move {
            let _hold = worker_events;
        });
        supervise_spawned_worker(
            inner,
            events_tx,
            session::until_closed(&nowhere),
            move || {
                recorded_flag.store(true, Ordering::SeqCst);
            },
        )
        .await;
        assert!(
            !recorded.load(Ordering::SeqCst),
            "clean exit must not record a worker panic"
        );
        assert!(
            events_rx.recv().await.is_none(),
            "clean exit must close events without WorkerCrashed"
        );
    }

    /// The work a crash stops answers what it owed as the runtime drops it, a moment
    /// after the unwind: the crash is told only after those answers, as the app reads no
    /// answer of this worker after it. Before, a send stopped part-way could answer after
    /// the crash was told, and the files and caption that went were given back too.
    #[tokio::test]
    async fn a_crash_is_told_after_the_answers_of_the_work_it_stopped() {
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let owed = Owed::new(
            events_tx.clone(),
            MatrixEvent::TextNotSent {
                send: 3,
                reason: STOPPED.to_owned(),
            },
        );
        let worker_events = events_tx.clone();
        let inner = rt::spawn(async move {
            let _hold = worker_events;
            panic!("synthetic worker panic");
        });
        // Dropped well after the unwind.
        let late = rt::spawn(async move {
            rt::sleep(Duration::from_millis(300)).await;
            drop(owed);
        });
        supervise_spawned_worker(inner, events_tx, async { true }, || {}).await;
        late.await.unwrap();
        let mut told = Vec::new();
        while let Some(event) = events_rx.recv().await {
            told.push(event);
        }
        assert!(
            matches!(
                told.as_slice(),
                [
                    MatrixEvent::TextNotSent { send: 3, .. },
                    MatrixEvent::WorkerCrashed
                ]
            ),
            "{told:?}"
        );
    }

    /// After a crash, the restart is announced only once no file of the crashed
    /// session's stores is open any more: what the unwind dropped closes them a moment
    /// later, and the next worker opens them again (or sets them aside).
    #[tokio::test]
    async fn a_crash_is_announced_only_once_the_stores_files_are_closed() {
        /// Tells the test once the panic unwinds the task. That comes after the panic
        /// hook, which can take long to print a backtrace: from then on the supervisor
        /// has the crash in hand, so a window measured from here is not eaten by it.
        struct Unwound(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Unwound {
            fn drop(&mut self) {
                if let Some(told) = self.0.take() {
                    let _ = told.send(());
                }
            }
        }

        let store_dir = std::env::temp_dir().join(format!(
            "matrix-rat-supervise-store-open-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&store_dir);
        std::fs::create_dir_all(&store_dir).unwrap();
        // A file of the stores the unwind left open (the blocking threads close it later).
        let open = std::fs::File::create(store_dir.join("matrix-sdk-state.sqlite3")).unwrap();
        if session::store_open_below(store_dir.clone()).await.is_none() {
            eprintln!("skipped: without /proc what is open cannot be told");
            drop(open);
            let _ = std::fs::remove_dir_all(&store_dir);
            return;
        }
        let (unwound_tx, unwound_rx) = tokio::sync::oneshot::channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let worker_events = events_tx.clone();
        let inner = rt::spawn(async move {
            let _hold = worker_events;
            let _unwound = Unwound(Some(unwound_tx));
            panic!("synthetic worker panic");
        });
        let stores = store_dir.clone();
        let supervisor = rt::spawn(supervise_spawned_worker(
            inner,
            events_tx,
            async move { session::until_closed(&stores).await },
            || {},
        ));
        tokio::time::timeout(Duration::from_secs(10), unwound_rx)
            .await
            .expect("the task unwinds")
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(400), events_rx.recv())
                .await
                .is_err(),
            "the crash was announced while a store file was still open"
        );
        drop(open);
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), events_rx.recv()).await,
            Ok(Some(MatrixEvent::WorkerCrashed))
        ));
        supervisor.await.unwrap();
        let _ = std::fs::remove_dir_all(&store_dir);
    }

    /// A wait for the stores' files that never ends (a look at a folder on a mount that
    /// does not answer) holds a crash's announcement for its bound only.
    #[tokio::test(start_paused = true)]
    async fn a_crash_is_announced_after_the_bound_when_the_stores_never_close() {
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let worker_events = events_tx.clone();
        let inner = rt::spawn(async move {
            let _hold = worker_events;
            panic!("synthetic worker panic");
        });
        // The supervisor has the crash once the task is over.
        let crashed = loop {
            if inner.is_finished() {
                break tokio::time::Instant::now();
            }
            tokio::task::yield_now().await;
        };
        let supervisor = rt::spawn(supervise_spawned_worker(
            inner,
            events_tx,
            std::future::pending(),
            || {},
        ));
        let told = tokio::time::timeout(Duration::from_secs(600), events_rx.recv())
            .await
            .expect("the crash was never announced");
        assert!(matches!(told, Some(MatrixEvent::WorkerCrashed)));
        let waited = crashed.elapsed();
        let bound = session::CLOSE_MOST + Duration::from_secs(1);
        assert!(
            waited >= bound && waited < bound + Duration::from_millis(100),
            "announced after {waited:?}"
        );
        supervisor.await.unwrap();
    }

    /// Unwinding a task that owns session managers and event handler drop guards drops
    /// `Client` (no `Calls` handler `Arc` cycle) and aborts every background task so
    /// `events` closes immediately without calling `.stop()` (`A4-1`).
    #[tokio::test]
    async fn worker_unwind_drops_client_and_closes_events_without_calling_stop() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let weak_client = client.downgrade();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();

        let task = rt::spawn(async move {
            let (_ignored_tx, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
            let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
            let own_room_names = people::OwnRoomNames::default();
            let left = left::LeftRooms::default();
            let notification_settings = client.notification_settings().await;
            let space_service =
                std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
            let people = people::People::start(
                client.clone(),
                events_tx.clone(),
                own_refresh.clone(),
                own_room_names.clone(),
                left.clone(),
                direct::Door::default(),
            );
            let relist = std::sync::Arc::new(tokio::sync::Notify::new());
            let manager = manage::Manager::new(
                client.clone(),
                events_tx.clone(),
                own_room_names.clone(),
                people.sync_poke(),
                own_refresh.clone(),
                left.clone(),
                notification_settings.clone(),
                relist,
                std::sync::Arc::clone(&space_service),
            );
            let manage_refresh = manager.refresh_signal();

            let _timelines = rooms::Timelines::new(
                client.clone(),
                events_tx.clone(),
                ignored.clone(),
                own_refresh.subscribe(),
                own_room_names,
                left.clone(),
            );
            let _people = people;
            let _manager = manager;
            let calls = calls::Calls::new(
                client.clone(),
                events_tx.clone(),
                ignored.clone(),
                left.clone(),
                true,
                notification_settings,
            );
            let _rtc_guard = calls.register_handler();
            let emote_mgr = emotes::EmoteManager::new(
                client.clone(),
                events_tx.clone(),
                left.clone(),
                space_service,
                manage_refresh.clone(),
            );
            let _emote_guards = emote_mgr.register_handlers(&client);
            let _state_guard = watch_room_state::<
                matrix_sdk::ruma::events::room::name::SyncRoomNameEvent,
            >(&client, &manage_refresh);
            let _agent = agent::Agent::new(
                client.clone(),
                events_tx.clone(),
                ignored,
                left,
                Metadata::Keep,
            );

            // Simulate an unexpected panic in the session loop — `.stop()` is never called.
            panic!("simulated mid-session unwind");
        });

        let join_err = task.await.expect_err("task should panic");
        assert!(join_err.is_panic());

        // Drain any initial event (`OwnProfile`) until EOF; must close promptly.
        let closed = rt::timeout(Duration::from_secs(3), async {
            while events_rx.recv().await.is_some() {}
        })
        .await;
        assert!(
            closed.is_ok(),
            "all background tasks holding events_tx must abort on unwind"
        );

        // Give aborted tasks a brief turn to release their dropped futures and `Client` clones.
        let released = rt::timeout(Duration::from_secs(3), async {
            while weak_client.get().is_some() {
                tokio::task::yield_now().await;
                rt::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            released.is_ok(),
            "Client must drop on unwind with zero Arc cycle in event handlers"
        );
    }

    /// Unwinding a task that started a REAL `SyncService`
    /// genuinely held in `State::Running` (sliding-sync request held open by the stand-in
    /// server) drops `SyncStopGuard`, which stops `SyncService` so the `Client` drops
    /// before any respawn. Without `SyncStopGuard`, `SyncService` stays running forever.
    #[tokio::test]
    async fn worker_unwind_with_real_sync_service_stops_sync_and_drops_client() {
        let client = left::testing::Server {
            hold_sliding_sync: true,
            ..Default::default()
        }
        .client()
        .await;
        let slot = ActiveClientSlot::default();
        slot.set(&client);
        assert!(slot.is_alive());

        let task = rt::spawn(async move {
            let sync = std::sync::Arc::new(
                SyncService::builder(client.clone())
                    .with_room_list_timeline_limit(20)
                    .build()
                    .await
                    .expect("build real SyncService against stand-in server"),
            );
            let _sync_guard = SyncStopGuard::new(sync.clone(), SyncStarted::now());
            let state = sync.state();
            sync.start().await;
            // Verify sliding-sync is genuinely held in State::Running (never fell into
            // State::Error due to invalid sliding-sync body!).
            rt::sleep(Duration::from_millis(50)).await;
            assert!(
                matches!(state.get(), State::Running),
                "SyncService must still be genuinely Running right before unwind (T1)"
            );
            // Drop `client` local and unwind without calling normal `sync.stop()`.
            drop(client);
            panic!("simulated worker panic with running SyncService");
        });

        let err = task.await.expect_err("task should panic");
        assert!(err.is_panic());
        assert!(
            slot.wait_until_dropped(Duration::from_secs(4)).await,
            "SyncStopGuard must stop SyncService on unwind so Client drops before respawn"
        );
    }

    /// cancelling/dropping `Worker::run_session` itself mid-session against
    /// a running sliding-sync stand-in drops `SyncStopGuard` and every handler/manager so
    /// the `Client` drops cleanly and `events` closes.
    #[tokio::test]
    async fn run_session_unwind_drops_client_and_closes_events() {
        let client = left::testing::Server {
            hold_sliding_sync: true,
            ..Default::default()
        }
        .client()
        .await;
        let slot = ActiveClientSlot::default();
        slot.set(&client);
        let (_cmd_tx, cmd_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-run-session-unwind-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut worker = Worker {
            paths: Paths {
                config_dir: dir.join("config"),
                data_dir: dir.join("data"),
                log_dir: dir.join("log"),
                runtime_dir: dir.join("run"),
                profile: "test-run-session-unwind".into(),
            },
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: cmd_rx,
            events: events_tx,
            fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            ended: Ended::default(),
            client_slot: slot.clone(),
        };
        let active = session::ActiveSession {
            client,
            target: ReauthTarget {
                homeserver: "http://127.0.0.1:1".to_owned(),
                user_id: left::testing::ME.to_owned(),
                device_id: "STANDIN".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            passphrase: String::new(),
            in_keyring: false,
            keyring_profile: None,
            crypto: Default::default(),
        };
        let left = left::LeftRooms::default();

        let handle = rt::spawn(async move {
            let _ = worker
                .run_session(&active, None, &left, &TokenWrites::default())
                .await;
            drop(active);
            drop(worker);
        });

        // Wait until `run_session` completes setup (SyncService::build + all_rooms + LoggedIn).
        let logged_in = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = events_rx.recv().await {
                if matches!(ev, MatrixEvent::LoggedIn { .. }) {
                    return true;
                }
            }
            false
        })
        .await
        .expect("run_session must emit LoggedIn");
        assert!(logged_in);
        assert!(slot.is_alive());

        // Abort `run_session` directly (dropping every guard/manager on its stack).
        handle.abort();
        let _ = handle.await;

        assert!(
            slot.wait_until_dropped(Duration::from_secs(4)).await,
            "dropping run_session mid-flight must stop SyncService and drop Client"
        );
        // Event channel closes once worker's event sender drops with run_session.
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while events_rx.recv().await.is_some() {}
        })
        .await;
        assert!(
            closed.is_ok(),
            "events channel must close when worker drops"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `wait_client_drop_fence` honors `Shutdown` and `Logout`
    /// immediately while waiting on a stuck `Client`, refuses non-control commands visibly,
    /// and returns `FenceOutcome::TimedOut` when the `Client` stays alive past the bound.
    #[tokio::test]
    async fn worker_side_a4_4_fence_honors_shutdown_logout_and_times_out() {
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let mut search_history = false;

        // 1. Shutdown preempts the 3 s fence immediately while refusing a queued Send first.
        let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
        tx.send(MatrixCmd::Send {
            room_id: "!a:x".to_owned(),
            message: crate::format::Outgoing::Text {
                plain: "during fence".to_owned(),
                html: None,
                mentions: None,
            },
            reply_to: None,
            send: 7,
        })
        .unwrap();
        tx.send(MatrixCmd::Shutdown).unwrap();
        let started = crate::time::Instant::now();
        let out = wait_client_drop_fence(
            || true,
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_secs(3),
        )
        .await;
        assert_eq!(out, FenceOutcome::Shutdown);
        assert!(started.elapsed() < Duration::from_secs(1));
        // Answered as not sent, so that its text goes back to its conversation.
        assert!(matches!(
            events_rx.try_recv(),
            Ok(MatrixEvent::TextNotSent { send: 7, .. })
        ));

        // 2. Logout preempts the fence immediately.
        let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
        tx.send(MatrixCmd::Logout).unwrap();
        let out = wait_client_drop_fence(
            || true,
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_secs(3),
        )
        .await;
        assert_eq!(out, FenceOutcome::Logout);

        // 3. Client staying alive past timeout returns TimedOut.
        let (_tx, mut rx) = unbounded_channel::<MatrixCmd>();
        let out = wait_client_drop_fence(
            || true,
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_millis(60),
        )
        .await;
        assert_eq!(out, FenceOutcome::TimedOut);

        // 4. Dropped Client returns Dropped immediately.
        let out = wait_client_drop_fence(
            || false,
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_secs(3),
        )
        .await;
        assert_eq!(out, FenceOutcome::Dropped);
    }

    /// `run_session` emits `LoggedIn` only after `SyncService::build()`
    /// and `all_rooms()` both succeed — an unauthenticated / failing setup emits no
    /// `MatrixEvent::LoggedIn`.
    #[tokio::test]
    async fn run_session_does_not_emit_logged_in_when_setup_fails() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (_cmd_tx, cmd_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let nowhere = std::env::temp_dir().join("matrix-rat-no-login-on-fail");
        let mut worker = Worker {
            paths: Paths {
                config_dir: nowhere.join("config"),
                data_dir: nowhere.join("data"),
                log_dir: nowhere.join("log"),
                runtime_dir: nowhere.join("run"),
                profile: "test-no-login-on-fail".into(),
            },
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: cmd_rx,
            events: events_tx,
            fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            #[cfg(not(target_family = "wasm"))]
            client_slot: ActiveClientSlot::default(),
            ended: Ended::default(),
        };
        let active = session::ActiveSession {
            client,
            target: ReauthTarget {
                homeserver: "http://127.0.0.1:1".to_owned(),
                user_id: "@alice:example.org".to_owned(),
                device_id: "DEV".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            passphrase: String::new(),
            in_keyring: false,
            keyring_profile: None,
            crypto: Default::default(),
        };
        let left = left::LeftRooms::default();
        let err = worker
            .run_session(&active, None, &left, &TokenWrites::default())
            .await;
        assert!(err.is_err(), "failing session setup must return Err");
        while let Ok(ev) = events_rx.try_recv() {
            assert!(
                !matches!(ev, MatrixEvent::LoggedIn { .. }),
                "LoggedIn must not be emitted when session setup fails: {ev:?}"
            );
        }
    }

    /// Panics inside `MatrixCmd::Recover` and `MatrixCmd::ReportContent` emit
    /// `RecoverResult(Err)` and `ReportResult(Err)` instead of wedging UI modals.
    #[tokio::test]
    async fn panicking_recover_and_report_content_emit_error_fallbacks() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let recovered = super::run_guarded_recover(tx.clone(), async {
            panic!("synthetic recover panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::RecoverResult(Err(_)))
        ));
        assert!(!recovered, "nothing is fetched after it");
        // Fetching what was caught while logged out follows a key that was accepted, and
        // only that; its own panic is told as well.
        for (result, goes_on) in [
            (Ok(Recovered::All), true),
            (Ok(Recovered::NotTheMainKey), true),
            (Err("no".to_owned()), false),
        ] {
            let recovered = super::run_guarded_recover(tx.clone(), async { result }).await;
            assert_eq!(recovered, goes_on);
            assert!(matches!(rx.try_recv(), Ok(MatrixEvent::RecoverResult(_))));
        }
        super::run_guarded_fetching(tx.clone(), async {
            panic!("synthetic fetching panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::Devices(DevicesEvent::Fetching(
                Fetching::Failed(Some(_))
            )))
        ));

        super::run_guarded_report_content(tx, async {
            panic!("synthetic report_content panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::ReportResult(Err(_)))
        ));
    }

    #[tokio::test]
    async fn respawned_token_saver_emits_session_saved_true_on_initial_good_save() {
        use std::sync::{Arc, Mutex};

        let (news, changes) = tokio::sync::broadcast::channel(4);
        let told = Arc::new(Mutex::new(Vec::new()));
        let told_clone = Arc::clone(&told);
        let saver = tokio::spawn(keep_tokens_saved_with_initial(
            changes,
            true,
            Unfenced::never(),
            || std::future::ready(TokensSave::Saved),
            move |saved| told_clone.lock().unwrap().push(saved),
            Duration::from_millis(20),
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            while told.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("initial good save on respawned saver must emit SessionSaved(true)");
        assert_eq!(*told.lock().unwrap(), vec![true]);
        drop(news);
        saver.await.unwrap();
    }

    #[tokio::test]
    async fn error_backoff_refuses_collect_archive_with_typed_archived_error() {
        let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let mut search_history = false;
        tx.send(MatrixCmd::Collect(CollectCmd::Archive {
            request: 42,
            room_id: "!a:x".to_owned(),
            span: crate::collect::Span::Everything,
            to: crate::files::SaveTo::Download,
            room_name: "Room A".to_owned(),
            file_name: "room-a.md".to_owned(),
        }))
        .unwrap();
        tx.send(MatrixCmd::Shutdown).unwrap();

        let action = wait_session_error_retry(
            &mut rx,
            &mut search_history,
            &events_tx,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(action, ErrorRetryAction::Shutdown);
        assert!(matches!(
            events_rx.try_recv(),
            Ok(MatrixEvent::Collect(CollectEvent::Archived {
                request: 42,
                result: Err(_),
            }))
        ));
    }

    /// Verifies that a genuine panic unwind drops `SyncStopGuard` and stops `SyncService`
    /// so the `Client` reference count drops to zero. Paired with
    /// `worker_unwind_with_real_sync_service_stops_sync_and_drops_client` (which cancels
    /// `run_session` directly, dropping all `run_session` locals in the same order),
    /// this covers both real panic unwinding of the stop guard and `run_session` teardown.
    #[tokio::test]
    async fn run_session_panic_unwind_stops_sync_and_drops_client() {
        let client = left::testing::Server {
            hold_sliding_sync: true,
            ..Default::default()
        }
        .client()
        .await;
        let slot = ActiveClientSlot::default();
        slot.set(&client);
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .build()
                .await
                .expect("build SyncService against sliding-sync stand-in"),
        );
        sync.start().await;
        let mut state_stream = sync.state();
        let running = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if matches!(
                    state_stream.get(),
                    matrix_sdk_ui::sync_service::State::Running
                ) {
                    return true;
                }
                if state_stream.next().await.is_none() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(
            running,
            "SyncService must reach State::Running before panic"
        );
        drop(state_stream);
        drop(client);

        let guard_handle = rt::spawn(async move {
            let _stop_guard = SyncStopGuard::new(sync, SyncStarted::now());
            panic!("synthetic mid-session panic unwind");
        });
        let join_err = guard_handle
            .await
            .expect_err("task must unwind via real panic");
        assert!(join_err.is_panic(), "must be a real panic, not an abort");

        assert!(
            slot.wait_until_dropped(Duration::from_secs(4)).await,
            "SyncStopGuard unwind drop must stop SyncService and drop Client"
        );
    }

    #[tokio::test]
    async fn run_active_session_emits_worker_needs_restart_when_client_outlives_fence() {
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        // Hold a strong clone outside `ActiveSession` so the drop fence times out.
        let _pinned = client.clone();

        let (_cmd_tx, cmd_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let nowhere = std::env::temp_dir().join("matrix-rat-active-session-fence");
        let mut worker = Worker {
            paths: Paths {
                config_dir: nowhere.join("config"),
                data_dir: nowhere.join("data"),
                log_dir: nowhere.join("log"),
                runtime_dir: nowhere.join("run"),
                profile: "test-active-session-fence".into(),
            },
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: cmd_rx,
            events: events_tx,
            fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            ended: Ended::default(),
            client_slot: ActiveClientSlot::default(),
        };
        let active = session::ActiveSession {
            client,
            target: ReauthTarget {
                homeserver: "http://127.0.0.1:1".to_owned(),
                user_id: "@alice:example.org".to_owned(),
                device_id: "DEV".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            passphrase: String::new(),
            in_keyring: false,
            keyring_profile: None,
            crypto: Default::default(),
        };
        let mut pending = None;
        let keep_running = worker
            .run_active_session_with_delays(
                active,
                None,
                &mut pending,
                Duration::from_millis(20),
                Duration::from_millis(60),
            )
            .await;
        assert!(
            !keep_running,
            "run_active_session must stop worker when old Client outlives fence"
        );
        let mut saw_restarting = false;
        let mut saw_needs_restart = false;
        while let Ok(ev) = events_rx.try_recv() {
            if matches!(ev, MatrixEvent::SessionRestarting) {
                saw_restarting = true;
            }
            if matches!(ev, MatrixEvent::WorkerNeedsRestart) {
                saw_needs_restart = true;
            }
        }
        assert!(saw_restarting, "expected SessionRestarting before retry");
        assert!(
            saw_needs_restart,
            "expected WorkerNeedsRestart when Client stayed alive past fence"
        );
    }

    /// The room whose message [`an_indexed_session`] indexed, and a word of it.
    const INDEXED_ROOM: &str = "!indexed:localhost";
    const INDEXED_WORD: &str = "mooncake";

    /// A session of a fake server, in a profile of its own under `root`, whose client
    /// synced a room with a message and indexed it; the server goes with it.
    async fn an_indexed_session(
        root: &std::path::Path,
    ) -> (super::spaces::fake::Server, Paths, session::ActiveSession) {
        use super::spaces::fake;
        use matrix_sdk::authentication::SessionTokens;
        use matrix_sdk::authentication::matrix::MatrixSession;
        let said = serde_json::json!({
            "type": "m.room.message",
            "content": { "msgtype": "m.text", "body": format!("a {INDEXED_WORD} for everyone") },
            "sender": "@bob:localhost",
            "event_id": "$said",
            "origin_server_ts": 1_700_000_000_000_u64,
        });
        let mut room = fake::joined(false, vec![]);
        room["timeline"] = serde_json::json!({ "events": [said], "limited": false });
        let server =
            fake::Server::start(serde_json::json!({ "join": { INDEXED_ROOM: room } })).await;
        let _ = std::fs::remove_dir_all(root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "test".into(),
        };
        paths.create_dirs().unwrap();
        let client = session::offline_client(&paths, &server.url, "a passphrase", false)
            .await
            .unwrap();
        client
            .restore_session(matrix_sdk::AuthSession::Matrix(MatrixSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "FAKE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while found_in_index(&client).await == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the index never found it");
        let active = session::ActiveSession {
            target: ReauthTarget {
                homeserver: server.url.clone(),
                user_id: fake::ME.to_owned(),
                device_id: "FAKE".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            client,
            passphrase: "a passphrase".to_owned(),
            in_keyring: false,
            keyring_profile: None,
            crypto: Default::default(),
        };
        (server, paths, active)
    }

    /// How many messages a search of [`INDEXED_ROOM`]'s index finds.
    async fn found_in_index(client: &Client) -> usize {
        let room = client
            .get_room(INDEXED_ROOM.try_into().unwrap())
            .expect("the room");
        room.search(INDEXED_WORD, 10, None)
            .await
            .map_or(0, |result| result.total_count)
    }

    /// Whether the search index of `paths` is closed and its room's folder gone.
    async fn assert_index_closed_and_gone(paths: &Paths, held: &Client) {
        assert_eq!(
            found_in_index(held).await,
            0,
            "the room's index is still open"
        );
        assert!(!paths.search_dir().join(INDEXED_ROOM).exists());
        match session::store_open_below(paths.search_dir()).await {
            Some(open) => assert!(!open, "a file of the index is still open"),
            None => eprintln!("skipped: without /proc what is open cannot be told"),
        }
    }

    /// A logout during the drop fence of a restart, while the SDK's own tasks still hold
    /// the client of the session that failed (`end_session` closed its stores, not its
    /// search index): before the logout deletes the folders, the index of the room the
    /// client opened is closed through that hold, and no file of the index is open.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_logout_during_the_drop_fence_closes_the_held_search_index_first() {
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-fence-logout-index-{}",
            std::process::id()
        ));
        let (_server, paths, active) = an_indexed_session(&root).await;

        // The session failed and `end_session` closed it, while a task holds the client.
        let held = active.client.clone();
        let weak_client = active.client.downgrade();
        session::close(&paths, active).await;
        close_held_index_for_good(&paths, &weak_client, Duration::from_millis(100)).await;

        assert_index_closed_and_gone(&paths, &held).await;
        drop(held);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// "Log out" on the re-authenticate form after a soft logout, while the SDK's own
    /// tasks still hold the client of the session that ended (closed, not for good):
    /// before the logout deletes the folders, the index of the room the client opened is
    /// closed through that hold, and no file of the index is open.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_logout_after_a_soft_logout_closes_the_held_search_index_first() {
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-soft-logout-index-{}",
            std::process::id()
        ));
        let (_server, paths, active) = an_indexed_session(&root).await;
        let held = active.client.clone();
        let (commands, command_rx) = unbounded_channel();
        let (events, mut events_rx) = crate::matrix::matrix_event_channel();
        let mut worker = Worker {
            paths: paths.clone(),
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: command_rx,
            events,
            fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            ended: Ended::default(),
            client_slot: ActiveClientSlot::default(),
        };

        // The server ended the session softly; the form waits.
        let (pending, marked) = worker
            .end_soft_logout(active, &left::LeftRooms::default())
            .await;
        assert!(marked, "its store gives its drafts");
        let PendingAuth::Reauth {
            target,
            passphrase,
            in_keyring,
            keyring_profile,
            held: weak_client,
            ..
        } = pending
        else {
            panic!("the re-authenticate form must wait");
        };
        commands.send(MatrixCmd::Logout).unwrap();
        commands.send(MatrixCmd::Shutdown).unwrap();
        let next = worker
            .wait_for_login(
                Some((target, passphrase, in_keyring, keyring_profile)),
                weak_client,
                None,
                None,
            )
            .await;
        assert!(next.is_none());
        let mut logged_out = false;
        while let Ok(event) = events_rx.try_recv() {
            logged_out |= matches!(event, MatrixEvent::LoggedOut);
        }
        assert!(logged_out);

        assert_index_closed_and_gone(&paths, &held).await;
        drop(held);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn offline_client_tracked_registers_client_in_slot_immediately() {
        let dir =
            std::env::temp_dir().join(format!("matrix-rat-tracked-slot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            log_dir: dir.join("log"),
            runtime_dir: dir.join("run"),
            profile: "test-tracked-slot".into(),
        };
        paths.create_dirs().unwrap();
        let slot = ActiveClientSlot::default();
        assert!(!slot.is_alive());
        let (client, crypto) = session::offline_client_tracked(
            &paths,
            "http://127.0.0.1:1",
            "test-secret",
            false,
            Some(&slot),
        )
        .await
        .unwrap();
        assert!(
            slot.is_alive(),
            "offline_client_tracked must register Client immediately after build"
        );
        assert!(crypto.is_open());
        drop(client);
        assert!(!slot.is_alive());
        assert!(
            !crypto.is_open(),
            "the way to the crypto store held it open"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_room_list_is_taken_in_with_the_session_loop_s_own_waker_only() {
        // In a task of its own, as the session loop runs: the waker `block_on` polls with
        // can, in an optimised build, carry another copy of its vtable than its clones, and
        // then does not `will_wake` them although it is the same waker.
        let chained = tokio::spawn(async {
            // Keeps the wakers it waits with as the SDK's room list does (`async_cell`).
            let mut stream = crate::wakers::testing::Chains::default();
            for round in 0..50 {
                // A turn of the session loop for something else: the room list has nothing.
                tokio::select! {
                    biased;
                    Some(_) = stream.next() => panic!("nothing was ready"),
                    () = std::future::ready(()) => {}
                }
                // Then two batches at once: one waited for, the other taken in with it, as
                // the session loop does.
                stream.give(&[round, round + 1000]);
                assert!(stream.next().await.is_some());
                while let Some(Some(_)) =
                    crate::wakers::next_now(std::pin::Pin::new(&mut stream)).await
                {}
                assert!(stream.is_empty());
            }
            stream.chained()
        })
        .await
        .expect("the loop ran to its end");
        assert_eq!(
            chained, 0,
            "the room list was polled with a waker that is not the loop's"
        );
    }

    const TURNS: usize = 50;

    /// The session loop's states (the sync's, the room list's, recovery's) keep no waker
    /// for the loop's turns for other things.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_state_of_the_sdk_keeps_no_waker_for_turns_of_the_loop_it_did_not_wake() {
        use crate::wakers::testing::kept_over_turns;

        let client = left::testing::Server::default().client().await;
        let sync = SyncService::builder(client.clone()).build().await.unwrap();

        // As the SDK hands it out (eyeball's `Subscriber`): a waker more on every turn
        // while the state stays as it is. Not started, the sync stays idle.
        let mut bare = sync.state();
        let kept = kept_over_turns(&mut bare, TURNS);
        assert!(kept >= TURNS, "the state kept {kept} wakers");

        // As the session loop has them: the wrapper keeps the loop's waker once, the
        // state one of the wrapper's (recovery's state may change meanwhile, which lets
        // go of what it kept).
        let mut state = sync_states(&sync);
        assert_eq!(kept_over_turns(&mut state, TURNS), 0);
        assert!(state.kept() <= 1, "the state kept {} wakers", state.kept());
        let mut list = list_states(&sync);
        assert_eq!(kept_over_turns(&mut list, TURNS), 0);
        assert!(
            list.kept() <= 1,
            "the room list's state kept {} wakers",
            list.kept()
        );
        let mut recovery = verify::recovery_states(&client.encryption());
        assert_eq!(kept_over_turns(&mut recovery, TURNS), 0);
        assert!(
            recovery.kept() <= 1,
            "recovery's state kept {} wakers",
            recovery.kept()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_list_keeps_no_waker_for_turns_of_the_loop_it_did_not_wake() {
        use crate::wakers::testing::kept_over_turns;

        let client = left::testing::Server {
            joined: vec!["!a:localhost"],
            ..Default::default()
        }
        .client()
        .await;
        let sync = SyncService::builder(client.clone()).build().await.unwrap();
        let room_list = sync.room_list_service().all_rooms().await.unwrap();

        // As the SDK hands it out, its controller kept: its page size (eyeball's
        // `Subscriber`, polled on every poll of the list) keeps a waker more on every turn.
        let (bare, controller) = room_list.entries_with_dynamic_adapters(ROOM_PAGE);
        controller.set_filter(Box::new(new_filter_non_left()));
        let mut bare = Box::pin(bare);
        let kept = kept_over_turns(&mut bare, TURNS);
        assert!(kept >= TURNS - 5, "the room list kept {kept} wakers");

        // As the session loop has it.
        let mut entries = room_list_entries(&room_list);
        assert_eq!(kept_over_turns(&mut entries, TURNS), 0);
        let settled = entries.kept();
        assert_eq!(kept_over_turns(&mut entries, TURNS), 0);
        // A stray wake would let the list be polled once more (and keep one more).
        assert!(
            entries.kept() <= settled + 2,
            "the room list kept {} wakers, {settled} after its first turns",
            entries.kept()
        );
        assert!(
            settled < TURNS / 2,
            "the room list kept {settled} wakers over its first turns"
        );
        drop(controller);
    }

    /// Nor for the batches it brings: each wakes it, and each poll of the list polls its
    /// page size, which kept a waker each time while its controller was there (it never
    /// changes), for the whole session.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_list_keeps_no_waker_for_the_batches_it_brings() {
        const BATCHES: usize = 20;

        let client = left::testing::Server {
            joined: vec!["!a:localhost"],
            ..Default::default()
        }
        .client()
        .await;
        let sync = SyncService::builder(client.clone()).build().await.unwrap();
        let room_list = sync.room_list_service().all_rooms().await.unwrap();
        let mut entries = room_list_entries(&room_list);
        // As the session loop takes them in: one waited for, then what is ready with it.
        async fn batch<S: futures::Stream + Unpin>(entries: &mut S) {
            let first = rt::timeout(Duration::from_secs(10), entries.next()).await;
            assert!(matches!(first, Ok(Some(_))), "a batch came");
            while let Some(Some(_)) =
                crate::wakers::next_now(std::pin::Pin::new(&mut *entries)).await
            {}
        }
        // The rooms as they are.
        batch(&mut entries).await;
        let settled = entries.kept();
        for n in 0..BATCHES {
            let room = format!("!r{n}:localhost");
            let room = matrix_sdk::ruma::RoomId::parse(room.as_str()).unwrap();
            client.join_room_by_id(&room).await.unwrap();
            batch(&mut entries).await;
        }
        assert!(
            entries.kept() <= settled + 2,
            "the room list kept {} wakers after {BATCHES} batches, {settled} after its first",
            entries.kept()
        );
    }

    /// The order of the room list in a second session with a kept store, after a message
    /// came for the room at the bottom, its latest message shown or not (`previews`; in
    /// the first session they are on): the ids, top first.
    async fn order_after_a_message(previews: bool) -> Vec<String> {
        use super::spaces::fake;
        use serde_json::{Value, json};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let said = |id: &str, at: u64, body: &str| {
            json!({
                "type": "m.room.message",
                "event_id": id,
                "sender": "@bob:localhost",
                "origin_server_ts": at,
                "content": { "msgtype": "m.text", "body": body },
            })
        };
        // `stamp` is the room's place in the server's order.
        let room = |name: &str, stamp: u64, message: Value| {
            json!({
                "name": name,
                "initial": true,
                "bump_stamp": stamp,
                "required_state": [
                    fake::state("m.room.create", "", json!({ "creator": fake::ME })),
                    fake::state("m.room.member", fake::ME, json!({ "membership": "join" })),
                ],
                "timeline": [message],
            })
        };
        let news = Arc::new(AtomicBool::new(false));
        let sync = fake::syncing({
            let news = news.clone();
            move |answer| match answer {
                0 => Some(json!({
                    "!top:localhost": room("Top", 200, said("$top", 2_000, "later")),
                    "!low:localhost": room("Low", 100, said("$low", 1_000, "long ago")),
                })),
                1 if news.load(Ordering::SeqCst) => Some(json!({ "!low:localhost": {
                    "bump_stamp": 300,
                    "timeline": [said("$news", 3_000, "news")],
                } })),
                _ => None,
            }
        });
        let server = fake::Server::answering(json!({}), Box::new(sync)).await;
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-order-{previews}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "order".into(),
        };
        paths.create_dirs().unwrap();
        // Reads on until the list is as `wanted`, for some seconds; answers with the last.
        async fn list_until(
            events: &mut MatrixEventRx,
            wanted: impl Fn(&[RoomSummary]) -> bool,
        ) -> Vec<RoomSummary> {
            let mut last = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(8), async {
                while !wanted(&last) {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                        MatrixEvent::Rooms(rooms) => last = rooms,
                        _ => {}
                    }
                }
            })
            .await;
            last
        }
        async fn logged_in(events: &mut MatrixEventRx) {
            let there = async {
                while !matches!(
                    events.recv().await.expect("worker stopped"),
                    MatrixEvent::LoggedIn { .. }
                ) {}
            };
            let there = tokio::time::timeout(Duration::from_secs(15), there).await;
            there.expect("logged in");
        }
        let ids = |rooms: &[RoomSummary]| -> Vec<String> {
            rooms.iter().map(|room| room.id.clone()).collect()
        };

        // The first session, with previews: each room gets its latest message.
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        logged_in(&mut events).await;
        handle.send(MatrixCmd::Previews(true));
        let first = list_until(&mut events, |rooms| {
            rooms.len() == 2 && rooms.iter().all(|room| room.preview.is_some())
        })
        .await;
        assert!(first.iter().all(|room| room.preview.is_some()));
        assert_eq!(ids(&first), ["!top:localhost", "!low:localhost"]);
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}

        // The second one: the message has come meanwhile.
        news.store(true, Ordering::SeqCst);
        let (handle, mut events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        logged_in(&mut events).await;
        handle.send(MatrixCmd::Previews(previews));
        let last = list_until(&mut events, |rooms| {
            rooms
                .first()
                .is_some_and(|room| room.id == "!low:localhost")
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
        let shown = last.iter().any(|room| room.preview.is_some());
        assert!(previews || !shown, "no line is made while they are off");
        ids(&last)
    }

    /// The SDK sorts the room list by the time of each room's latest message. It keeps that
    /// time with the room, and goes on with it only for rooms that are followed. Without
    /// previews nobody here asks for that: the SDK's sync does, for each room it brings news
    /// of. Should it stop to, the room would keep its old place, with a time from when the
    /// previews were on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_with_a_new_message_moves_up_with_previews_and_without_them() {
        for previews in [true, false] {
            assert_eq!(
                order_after_a_message(previews).await,
                ["!low:localhost", "!top:localhost"],
                "previews: {previews}"
            );
        }
    }
}
