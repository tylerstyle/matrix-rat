//! Application state and input handling. The event loop is the shell's (`shell::terminal`).

#[cfg(all(test, not(target_family = "wasm")))]
mod again;
mod attach;
mod begun;
mod big_upload;
mod catching;
mod code;
mod code_colours;
pub mod collect;
mod commands;
mod complete;
mod crash;
mod details;
mod devices;
mod direct_retry;
mod doctor;
mod drafts;
mod drawn;
mod edits_out;
mod emoji_browser;
mod emotes;
mod external_editor;
mod files;
mod first_room;
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) mod fresh;
mod fs_query;
mod gallery;
pub mod global_search;
pub(crate) mod grant;
mod held;
mod identity;
#[cfg(any(test, feature = "fuzzing"))]
mod inventory;
mod keybinds;
mod keywords;
#[cfg(test)]
mod late_news;
mod lists;
#[cfg(test)]
mod measure;
mod media;
mod menu;
mod moderation;
mod notes;
mod once;
mod palette;
mod paste_picture;
mod people;
mod person;
mod picked;
#[cfg(test)]
mod platform;
mod playback;
mod poll;
mod previews;
mod push;
mod qr_login;
pub(crate) mod question;
mod queued;
#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
pub(crate) mod random;
mod recovery;
mod replaced;
mod rooms;
mod rooms_bar;
mod rowguard;
mod safety;
#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
mod samples;
mod saved;
pub mod search;
mod selected;
mod sends_wait;
mod spaces;
mod text_field;
mod thread;
mod thread_list;
mod title;
mod transcode;
mod twice;
mod typed;
mod unread;
mod unsure;
mod verify;
mod video;
mod voice;
mod waited;

pub(crate) use attach::Scope;
pub use attach::{AttachState, ReloadLoses};
#[cfg(not(target_family = "wasm"))]
pub use drafts::{
    PendingDraftsFile, PendingDraftsLoad, bring_back_pending_drafts, empty_pending_drafts_in_place,
    keep_left_out_drafts, load_pending_drafts_for_user, write_pending_drafts,
};
pub use emoji_browser::{
    BrowserDraftLine, BrowserEmojiEntry, BrowserEmojiSection, BrowserEmojiState, BrowserQuickReact,
};
#[cfg(not(target_family = "wasm"))]
pub(crate) use fs_query::AVATAR_PREPARE_TIMEOUT;
#[cfg(not(target_family = "wasm"))]
pub use fs_query::{FsKindKey, FsQuery, FsReply};
pub(crate) use media::ViewerNav;
#[cfg(not(target_family = "wasm"))]
pub use notes::WavRequest;
pub use picked::FilePlace;
pub use playback::{AudioState, AudioView};
pub use selected::SelectedText;
pub use text_field::{EnterHint, LineKind, SecretKind, TextFocus, TextKind, TextPlace};
pub use transcode::ConvertView;
pub use voice::{RecordingView, TakePhase};

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use ratatui::layout::Rect;

use crate::action::{Action, Dir, Pane};
use crate::composer::Composer;
use crate::config::Config;
use crate::format::Outgoing;
use crate::identity::Warning;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crate::keymap::{self, Context, Keymap};
use crate::lineedit::{EditKeys, EditOutcome, LineEdit};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixHandle, Recovered, RecoveryStatus, RoomCategory, RoomSummary,
    SyncStatus,
};
use crate::modal::{
    EmojiPicker, LoginForm, Modal, Pick, ReportForm, Setting, SettingKind, SettingsMenu,
};
use crate::model::{
    ItemRef, Message, MsgKind, OWN_NAME, Reaction, Room, RoomKind, SendState, demo_rooms,
};
use crate::probes::Probes;
use crate::storage::{Key, Storage};
use crate::theme::{ColorScheme, DEFAULT_LIGHT_THEME, DEFAULT_THEME, Theme};
use crate::time::Instant;
use crate::ui::hit::{Button, HitId, HitMap, InputTarget};
use crate::ui::{SIDEBAR_MIN, max_sidebar};
use question::{About, By, Pressed};

const TOAST_TIME: Duration = Duration::from_secs(3);
/// Truncated toasts (`…`, tappable for full text) stay longer so mobile users have time
/// to read and tap them. So do long ones, wherever they fit.
const TOAST_LONG_TIME: Duration = Duration::from_secs(8);
/// The columns of text that can be read in [`TOAST_TIME`].
const TOAST_SHORT: usize = 60;
/// How long a count-based notification waits for a detailed one to take its place,
/// and for how long a detailed one stands for its room.
const COUNT_NOTICE_WAIT: Duration = Duration::from_millis(1500);
const DETAILED_COVERS: Duration = Duration::from_secs(10);
/// For how long a count-based one stands for a detailed one that comes late: that one is
/// for a message no older than this.
const COUNTED_COVERS: Duration = crate::matrix::NOTICE_FRESH;
/// Notification limits: per room, and in all within a window.
const NOTICE_PER_ROOM: Duration = Duration::from_secs(5);
const NOTICE_WINDOW: Duration = Duration::from_secs(30);
const NOTICE_MOST: usize = 6;
/// Unread counts that rise right after login are the backlog arriving, not news.
const SESSION_SETTLE: Duration = Duration::from_secs(20);
const WHEEL_LINES: usize = 3;
/// Requests for newer messages of a slice that brought nothing to show (only hidden
/// events) before giving up on filling the view by ourselves.
const MAX_EMPTY_FORWARD: u8 = 5;

/// Where a key came from, for the one step that tells them apart (`App::on_key_from`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyFrom {
    /// A keyboard, or a key the shell passes on as one.
    Keys,
    /// The key bar's `↵` with no `Ctrl` or `Alt` on
    /// ([`crate::input::ShellCommand::Enter`]).
    BarEnter,
}

/// Summary of unsent work rescued during [`App::clear_in_flight_for_restart`].
#[derive(Clone, Copy, Default)]
pub(crate) struct RestartRescue {
    pub(crate) returned_files: bool,
    pub(crate) restored_text: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeMode {
    Normal,
    /// Replying to the message at this index.
    Reply(usize),
    /// Editing the message at this index.
    Edit(usize),
}

/// What `App` asks of the desktop. The shell does it (see `shell::terminal::run`):
/// `App` starts no program and touches no window itself.
#[derive(Clone, PartialEq, Eq)]
pub enum OsRequest {
    /// A link, or a saved file, for the desktop's program for it (`xdg-open`).
    Open(String),
    /// Our window to the front: a desktop notification was clicked. The
    /// `notification_click_command` setting (see `focus`).
    RaiseWindow(String),
    /// The icon files written for desktop notifications go, and so does whatever is
    /// still on its way to be written: the session ended.
    ClearNoticeIcons,
    /// Remove the persisted local crash note (`last-crash.txt` on terminal, `mr.crash_note`
    /// in browser `localStorage`) when the user clears it in `Modal::CrashNote`.
    ClearCrashNote,
    /// Ask the browser for notification permission (emitted from "Allow notifications"
    /// inside a user gesture; ignored by the terminal shell).
    RequestNotificationPermission,
    /// The browser's: subscribe for pushes with the gateway's key (asking for
    /// notifications first where they are not allowed yet, inside the user's gesture),
    /// keeping a subscription made with this key, and answer
    /// `App::on_push_subscribed`. The terminal never gets it.
    PushSubscribe {
        request: u64,
        key: [u8; crate::push::KEY_LEN],
    },
    /// The browser's: drop the subscription for pushes, if there is one, and answer
    /// `App::on_push_unsubscribed` with it. The terminal never gets it.
    PushUnsubscribe { request: u64 },
    /// The browser's: the page goes to this address (a login by the browser, to the
    /// account service). The terminal never gets it.
    Navigate(String),
    /// The browser's: the page loads anew (after a logout, so that its start deletes the
    /// stores the SDK still holds open). The terminal never gets it.
    Reload,
    /// The browser's file picker, inside the user's gesture (Attach, and the avatar
    /// fields): only pictures if `images_only`, several files if `multiple`. What is
    /// chosen comes back through `App::on_files_for`, with the place that `App::file_place`
    /// names as the picker opens; nothing, if the picker is cancelled.
    /// Asked only on [`Platform::Browser`](crate::platform::Platform::Browser): the
    /// terminal takes paths.
    PickFiles { images_only: bool, multiple: bool },
    /// Save a file through the browser (a downloaded attachment or a room archive): the
    /// shell builds a `Blob` of `bytes` with `mime` and triggers a download under `name`
    /// (already cleaned; see `crate::files::safe_name`). Asked only on
    /// [`Platform::Browser`](crate::platform::Platform::Browser): the terminal writes
    /// into its download folder.
    Download {
        name: String,
        mime: String,
        content: crate::files::Content,
    },
    /// [`OsRequest::Download`] of a text that is secret (the recovery key, from the key
    /// backup popup): a `text/plain` file under `name`. The text is wiped from memory
    /// when the request is dropped, once handed to the browser.
    DownloadSecret {
        name: String,
        text: zeroize::Zeroizing<String>,
    },
    /// Read plain text from the browser clipboard (`navigator.clipboard.readText()`)
    /// inside a user gesture (the composer menu's or key bar's "Paste" entry on mobile
    /// browsers that show no native callout over the invisible field). The shell echoes
    /// `id` back via `App::on_clipboard_paste(id, text)` or `App::on_paste_failed(id)`.
    ReadClipboard { id: u64 },
    /// The browser's: ask for the origin's storage estimate
    /// (`navigator.storage.estimate()`) for the doctor opened as `generation`; the shell
    /// answers with `App::on_storage_estimate`. The terminal never gets it.
    EstimateStorage { generation: u64 },
    /// The browser's: tell the waiting service worker to activate the new build and reload
    /// (`service_worker::choose_update`). The terminal never gets it.
    ApplyUpdate,
    /// The browser's: decode compressed message image bytes off wasm linear memory via
    /// `createImageBitmap`, scaled to fit `target`; answered with
    /// [`App::on_browser_image_decoded`]. `original` carries the header-parsed dimensions
    /// so browsers lacking `ImageBitmapOptions` resize support (Safari < 17) can enforce a
    /// safe unresized pixel cap before decoding. When `anim_id` is `Some(aid)`, the
    /// compressed `Blob` is also kept in the JS animation store (outside wasm memory)
    /// under the stable per-key `aid` (independent of the still bitmap `id`).
    /// The terminal never gets it.
    DecodeImage {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        target: (u32, u32),
        anim_id: Option<u64>,
    },
    /// The browser's: store already-fetched animated compressed bytes under the stable
    /// per-key `anim_id` in the JS animation store (independent of the still bitmap `id`,
    /// no re-decode of the still frame).
    StoreAnimBlob {
        anim_id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
    },
    /// The browser's: decode and downscale an oversized (`> 512×512`) fallback avatar off
    /// wasm linear memory via `createImageBitmap` + offscreen `<canvas>`; answered with
    /// [`App::on_browser_avatar_scaled`]. The terminal never gets it.
    DownscaleAvatar {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        /// `true` crops square for avatars (`96×96`); `false` preserves aspect ratio for
        /// custom emoji (`<= 128×128`).
        crop: bool,
    },
    /// The browser's: sample a small RGBA buffer (`max` ceiling) from a decoded
    /// `ImageBitmap` for half-block rendering; answered with [`App::on_browser_image_rgba`].
    /// The terminal never gets it.
    SampleBitmapRgba { id: u64, max: (u32, u32) },
    /// The browser's: `.close()` and drop decoded `ImageBitmap`s that were evicted,
    /// replaced, closed, or cleared. The terminal never gets it.
    ReleaseImages(Vec<u64>),
    /// The browser's: get its audio element ready to play, inside this gesture of the
    /// user's (the key or tap that starts a sound). An iPhone lets a page play sound only
    /// from a gesture, and the sound's bytes come later ([`OsRequest::PlayAudio`]).
    /// `voice`: a voice message, for the lock screen's generic words while it loads. The
    /// terminal never gets it.
    UnlockAudio { voice: bool },
    /// The browser's: the sound the element was readied for ([`OsRequest::UnlockAudio`])
    /// will not come (its download was given up or failed, or its bytes showed a kind the
    /// page cannot play). Unless another sound plays there, the element lets its silent
    /// clip go and the lock screen names nothing. The terminal never gets it.
    ReleaseAudio,
    /// The browser's: play `bytes` (a `Blob` of type `mime`; empty: the browser looks) as
    /// sound `id`, in place of any other. What the element does comes back through
    /// [`App::on_audio`]. `voice`: a voice message, for the lock screen's generic words.
    /// The terminal never gets it.
    PlayAudio {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        voice: bool,
        speed: crate::audio::PlaybackSpeed,
    },
    /// The browser's: play an unsent recorded voice-message preview `bytes` (`audio/ogg`)
    /// as sound `id` WITHOUT setting Media Session / lock-screen metadata. The terminal
    /// never gets it.
    PlayVoicePreview {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        speed: crate::audio::PlaybackSpeed,
    },
    /// The browser's: pause or go on, move, or stop sound `id`. The terminal never gets
    /// it.
    AudioControl {
        id: u64,
        control: crate::audio::Control,
    },
    /// The browser's: unlock its long-lived `<video>` element inside this user gesture so
    /// iOS Safari allows playback with sound once the bytes arrive via
    /// [`OsRequest::PlayVideo`]. The terminal never gets it.
    UnlockVideo,
    /// The browser's: the video prepared by [`OsRequest::UnlockVideo`] will not play
    /// (cancelled, failed, over cap, or unsupported sniffed container); drop any silent
    /// unlock clip unless a newer video plays. The terminal never gets it.
    ReleaseVideo,
    /// The browser's: load `content` into the `<video>` overlay as a `Blob` of static type
    /// `mime` (empty: let the browser probe) for attempt `id` and start playback. Outcomes
    /// come back through [`App::on_video`]. The terminal never gets it.
    PlayVideo {
        id: u64,
        content: crate::files::Content,
        mime: &'static str,
        gif_loop: bool,
    },
    /// The browser's: save the video already loaded in `<video>` (`Stage::Playing` or
    /// `Stage::TapToPlay`) straight from its existing `Blob` without re-fetching or
    /// re-decrypting. `name` is already cleaned with [`crate::files::safe_name`]. The
    /// terminal never gets it.
    DownloadVideo { name: String },
    /// The browser's: stop playback, clear `<video>` `src`, and revoke its `blob:` URL.
    /// The terminal never gets it.
    CloseVideo,
    /// The browser's: ask for the microphone (only on user action, when the opt-in
    /// setting is on) and record WebM/Opus as recording `id` within `limits`. Answers go
    /// through [`App::on_recording`]. The terminal never gets it.
    StartRecording {
        id: u64,
        limits: crate::audio::record::Limits,
    },
    /// The browser's: stop (keep) or cancel (discard) recording `id` and release the
    /// microphone track. The terminal never gets it.
    RecordControl {
        id: u64,
        control: crate::audio::record::RecordControl,
    },
}

/// Lifecycle state of the background Matrix worker as shown in the status bar (`A4-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum WorkerState {
    /// Normal operation (or `--demo`, which has no worker).
    #[default]
    Running,
    /// The worker crashed and the shell is waiting out the backoff before respawning it,
    /// or a manual restart is in flight.
    Restarting,
    /// The automatic restart budget was exhausted (>3 crashes in 5 minutes); the user must
    /// click `[ Restart ]` or run `Restart connection` from the command palette.
    Stopped,
}

/// What the browser's status line says about a new build from the service worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateBanner {
    #[default]
    None,
    Offer,
    AfterSending,
    Updating,
    /// Not the service worker's: the sync keeps failing with what the server sends, and
    /// a reload is offered in the same place (see [`App::banner`]).
    SyncReload,
}

/// What the logout's confirmation says it loses (`App::logout_losses`).
const LOGOUT_NO_BACKUP: &str = "Key backup is not on: encrypted messages read here may not \
     open again after logging out.";
const LOGOUT_EARLIER_STORE: &str = "Logging out also deletes the store kept here from an \
     earlier login of this account, with its keys.";
/// The logout's question says this too where the worker found it so.
pub(crate) const LOGOUT_CAUGHT: &str = "Messages sent while you are logged out are caught: \
     your recovery key fetches them.";

/// The status line's note while the session's refreshed tokens are not saved.
const SESSION_UNSAVED: &str = "session not saved: trying again";
/// What a toast says when that starts.
const SESSION_UNSAVED_LONG: &str = "Could not save the session here. matrix-rat tries again \
     every 30 seconds; until it works, the next start may ask you to log in again.";

/// Whether a room (by its id) is the one sought: `App::set_startup_room`.
pub type RoomTest = Box<dyn Fn(&str) -> bool>;

/// Maximum number of concurrent in-flight `OsRequest::ReadClipboard` requests remembered
/// before the oldest entry is evicted.
pub(super) const MAX_PENDING_PASTES: usize = 4;

impl OsRequest {
    /// Whether the shell still does it where the session ended before it came to it
    /// ([`App::forget_os_requests`]). What the user asked to have, and what takes something
    /// down, is done; what would begin something of a session that is over is not.
    fn outlives_the_session(&self) -> bool {
        match self {
            // The user asked to have it, and it is whole without the session. A recovery key
            // is needed most just then.
            Self::DownloadSecret { .. } | Self::Download { .. } | Self::Open(_) => true,
            // They take down what the session had, or stop it.
            Self::ClearNoticeIcons
            | Self::PushUnsubscribe { .. }
            | Self::ReleaseImages(_)
            | Self::ReleaseAudio
            | Self::ReleaseVideo
            | Self::CloseVideo
            | Self::RecordControl { .. }
            | Self::AudioControl {
                control: crate::audio::Control::Stop,
                ..
            } => true,
            // The app's or the page's, whoever is logged in; to `Navigate` is a login.
            Self::ClearCrashNote
            | Self::ApplyUpdate
            | Self::Reload
            | Self::Navigate(_)
            | Self::RequestNotificationPermission
            | Self::EstimateStorage { .. } => true,
            // The notification that was clicked is of the session: its window has nothing to
            // show for it.
            Self::RaiseWindow(_) => false,
            // It would tell this browser of the account's messages.
            Self::PushSubscribe { .. } => false,
            // They play, or would let the page play.
            Self::UnlockAudio { .. }
            | Self::PlayAudio { .. }
            | Self::PlayVoicePreview { .. }
            | Self::AudioControl {
                control:
                    crate::audio::Control::TogglePause
                    | crate::audio::Control::Seek(_)
                    | crate::audio::Control::SetSpeed(_),
                ..
            }
            | Self::UnlockVideo
            | Self::PlayVideo { .. } => false,
            // It is of the video that closes.
            Self::DownloadVideo { .. } => false,
            // The microphone, files and the clipboard, for a chat or a window that is gone.
            Self::StartRecording { .. } | Self::PickFiles { .. } | Self::ReadClipboard { .. } => {
                false
            }
            // Pictures that nothing shows any more.
            Self::DecodeImage { .. }
            | Self::StoreAnimBlob { .. }
            | Self::DownscaleAvatar { .. }
            | Self::SampleBitmapRgba { .. } => false,
        }
    }
}

/// Hand-written: a link, a file's path or name, its bytes and a command line are the
/// user's.
impl std::fmt::Debug for OsRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open(_) => "Open",
            Self::RaiseWindow(_) => "RaiseWindow",
            Self::ClearNoticeIcons => "ClearNoticeIcons",
            Self::ClearCrashNote => "ClearCrashNote",
            Self::RequestNotificationPermission => "RequestNotificationPermission",
            Self::PushSubscribe { request, .. } => {
                return write!(f, "PushSubscribe(request {request})");
            }
            Self::PushUnsubscribe { request } => {
                return write!(f, "PushUnsubscribe(request {request})");
            }
            Self::Navigate(_) => "Navigate",
            Self::Reload => "Reload",
            Self::PickFiles {
                images_only,
                multiple,
            } => {
                return f
                    .debug_struct("PickFiles")
                    .field("images_only", images_only)
                    .field("multiple", multiple)
                    .finish();
            }
            Self::Download { content, .. } => {
                return write!(f, "Download({} bytes)", content.size());
            }
            Self::DownloadSecret { .. } => "DownloadSecret",
            Self::ReadClipboard { .. } => "ReadClipboard",
            Self::EstimateStorage { generation } => {
                return write!(f, "EstimateStorage({generation})");
            }
            Self::ApplyUpdate => "ApplyUpdate",
            Self::DecodeImage {
                id,
                bytes,
                mime,
                original,
                target,
                anim_id,
            } => {
                return f
                    .debug_struct("DecodeImage")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("original", original)
                    .field("target", target)
                    .field("anim_id", anim_id)
                    .finish();
            }
            Self::StoreAnimBlob {
                anim_id,
                bytes,
                mime,
            } => {
                return f
                    .debug_struct("StoreAnimBlob")
                    .field("anim_id", anim_id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .finish();
            }
            Self::DownscaleAvatar {
                id,
                bytes,
                mime,
                original,
                crop,
            } => {
                return f
                    .debug_struct("DownscaleAvatar")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("original", original)
                    .field("crop", crop)
                    .finish();
            }
            Self::SampleBitmapRgba { id, max } => {
                return f
                    .debug_struct("SampleBitmapRgba")
                    .field("id", id)
                    .field("max", max)
                    .finish();
            }
            Self::ReleaseImages(ids) => {
                return f
                    .debug_struct("ReleaseImages")
                    .field("count", &ids.len())
                    .field("ids", ids)
                    .finish();
            }
            Self::UnlockAudio { voice } => {
                return f.debug_struct("UnlockAudio").field("voice", voice).finish();
            }
            Self::ReleaseAudio => "ReleaseAudio",
            Self::PlayAudio {
                id,
                bytes,
                mime,
                voice,
                speed,
            } => {
                return f
                    .debug_struct("PlayAudio")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("voice", voice)
                    .field("speed", speed)
                    .finish();
            }
            Self::PlayVoicePreview {
                id,
                bytes,
                mime,
                speed,
            } => {
                return f
                    .debug_struct("PlayVoicePreview")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("speed", speed)
                    .finish();
            }
            Self::AudioControl { id, control } => {
                return f
                    .debug_struct("AudioControl")
                    .field("id", id)
                    .field("control", control)
                    .finish();
            }
            Self::UnlockVideo => "UnlockVideo",
            Self::ReleaseVideo => "ReleaseVideo",
            Self::PlayVideo {
                id,
                content,
                mime,
                gif_loop,
            } => {
                return f
                    .debug_struct("PlayVideo")
                    .field("id", id)
                    .field("bytes_len", &content.size())
                    .field("mime", mime)
                    .field("gif_loop", gif_loop)
                    .finish();
            }
            Self::DownloadVideo { .. } => "DownloadVideo",
            Self::CloseVideo => "CloseVideo",
            Self::StartRecording { id, .. } => {
                return f
                    .debug_struct("StartRecording")
                    .field("id", id)
                    .finish_non_exhaustive();
            }
            Self::RecordControl { id, control } => {
                return f
                    .debug_struct("RecordControl")
                    .field("id", id)
                    .field("control", control)
                    .finish();
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideRow {
    Section(RoomKind),
    /// Index into `App::rooms`.
    Room(usize),
    /// The second line of a room: its latest message.
    Preview(usize),
}

#[derive(Debug, Default)]
pub struct SidebarState {
    /// Position of the keyboard cursor among the visible rooms.
    pub cursor: usize,
    pub filter: LineEdit,
    /// Whether the room filter was explicitly activated for typing (via
    /// `Action::FocusRoomFilter` / `"Find a room"`, tapping `HitId::RoomFilter`,
    /// typing/pasting/editing into the filter, or DOM focus arriving on `RoomFilter`).
    /// Stays `false` when passively landing on the room list to browse (`< Rooms`,
    /// `CloseChat`, `set_focus`, empty sidebar tap, session reset, or when the shell's
    /// native field loses DOM focus).
    pub filter_active: bool,
    /// Whether the room filter was opened to type into (`Action::FocusRoomFilter`, a click on
    /// it) and nothing was typed there since. After that its text says whether the keys are
    /// the filter's or the list's ([`TextPlace::RoomList`]).
    pub filter_opened: bool,
    /// Session-only quick filter: only show unread rooms (plus the open room).
    pub unread_only: bool,
    /// Session-only quick filter: only show direct chats (plus the open room).
    pub people_only: bool,
    pub width: u16,
    /// Put away by the user: one pane fills the window, the list when it has the focus.
    pub hidden: bool,
    pub scroll: usize,
    pub reveal_cursor: bool,
}

impl SidebarState {
    /// Whether the filter is being typed into: it has text, or was opened for some. The
    /// letters are the filter's then, and else the list's.
    pub(crate) fn typing_in_filter(&self) -> bool {
        self.filter_opened || !self.filter.is_empty()
    }

    /// The session ended: what was looked for in the list, and the place in it, are not the
    /// next one's. The look of the list stays.
    fn reset_session(&mut self) {
        let Self {
            cursor,
            filter,
            filter_active,
            filter_opened,
            unread_only,
            people_only,
            scroll,
            // The settings.
            width: _,
            hidden: _,
            // Only asks the next draw for the cursor's row.
            reveal_cursor: _,
        } = self;
        *cursor = 0;
        filter.clear();
        *filter_active = false;
        *filter_opened = false;
        *unread_only = false;
        *people_only = false;
        *scroll = 0;
    }
}

#[derive(Default)]
pub struct TimelineState {
    pub selected: Option<usize>,
    /// Rows scrolled up from the newest message.
    pub scroll: usize,
    /// Ask the next draw to bring the selected message into view.
    pub reveal_selected: bool,
    /// Ask the next draw to put the "new" line at the top of the view, if what is
    /// below it does not fit (else the newest message stays at the bottom).
    pub reveal_unread: bool,
    /// Visible rows, as of the last draw.
    pub page: usize,
    /// The selected message was drawn in the last frame (used by the height refit).
    pub selected_in_view: bool,
    /// Set by the draw when the oldest loaded message is on screen.
    pub want_older: bool,
    /// The oldest loaded message was on screen in the last draw (kept, where
    /// `want_older` is taken by the request it brings).
    pub at_top: bool,
    pub loading_older: bool,
    /// When the last request for older history could not be loaded (not the start). It
    /// is asked again once the sync is back, when the user scrolls up, or after a pause
    /// that grows with each failure in a row ([`older_retry_pause`]); not at once by itself
    /// while the view is not full, which would ask a server that is down over and over.
    pub older_failed: Option<crate::time::Instant>,
    /// Requests for older history in a row that could not be loaded.
    pub older_failures: u8,
    /// There is no older history to load.
    pub reached_start: bool,
    /// The user scrolled towards older messages since the last request.
    pub older_armed: bool,
    /// The rows do not fill the view (as of the last draw).
    pub view_full: bool,
    /// Message count when the running request for history was made.
    pub count_at_request: usize,
    /// Consecutive history requests that added nothing visible.
    pub empty_batches: u8,
    /// A history request failed: stop automatic viewport filling from looping, while
    /// leaving `reached_start == false` so explicit user retries still work.
    pub auto_fill_failed: bool,
    /// The messages were drawn in the last frame.
    pub drawn: bool,
    /// Event id of the newest message a read receipt was sent for.
    pub marked_read: Option<String>,
    /// Server unread state last marked as read for the open room, to avoid resending
    /// `MarkRead` every frame when unread messages are all ignored/hidden.
    pub hidden_read_state: Option<(String, u64, u32, bool, bool)>,
    /// Set when viewing an event-focused `/context` slice instead of the live tail.
    pub detached: bool,
    /// Set by the draw when the newest loaded row of a detached slice is on screen.
    pub want_newer: bool,
    pub loading_newer: bool,
    /// The forward end of the detached slice has reached the live tail.
    pub reached_end: bool,
    /// The user scrolled towards newer messages since the last forward request.
    pub newer_armed: bool,
    /// Message count when the running forward-pagination request was made.
    pub forward_count_at_request: usize,
    /// Consecutive forward-pagination requests that added nothing visible.
    pub empty_forward_batches: u8,
    /// New remote messages arrived on the room/thread's live timeline while detached.
    pub detached_new: u32,
    /// Which timeline generation last supplied the shown messages. Cleared on reset
    /// or when another timeline is requested so the next snapshot matches selection
    /// and pending replies or edits by event id instead of local timeline id.
    pub generation: Option<u64>,
}

/// Hand-written: what was marked read names an event and a room; only whether there is
/// one is shown.
impl std::fmt::Debug for TimelineState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineState")
            .field("selected", &self.selected)
            .field("scroll", &self.scroll)
            .field("reveal_selected", &self.reveal_selected)
            .field("reveal_unread", &self.reveal_unread)
            .field("page", &self.page)
            .field("selected_in_view", &self.selected_in_view)
            .field("want_older", &self.want_older)
            .field("loading_older", &self.loading_older)
            .field("older_failed", &self.older_failed.is_some())
            .field("older_failures", &self.older_failures)
            .field("reached_start", &self.reached_start)
            .field("older_armed", &self.older_armed)
            .field("view_full", &self.view_full)
            .field("at_top", &self.at_top)
            .field("count_at_request", &self.count_at_request)
            .field("empty_batches", &self.empty_batches)
            .field("auto_fill_failed", &self.auto_fill_failed)
            .field("drawn", &self.drawn)
            .field("marked_read", &self.marked_read.is_some())
            .field("hidden_read_state", &self.hidden_read_state.is_some())
            .field("detached", &self.detached)
            .field("want_newer", &self.want_newer)
            .field("loading_newer", &self.loading_newer)
            .field("reached_end", &self.reached_end)
            .field("newer_armed", &self.newer_armed)
            .field("forward_count_at_request", &self.forward_count_at_request)
            .field("empty_forward_batches", &self.empty_forward_batches)
            .field("detached_new", &self.detached_new)
            .field("generation", &self.generation)
            .finish()
    }
}

/// Where the composer's text was drawn, for mapping clicks to a cursor position.
#[derive(Debug, Default, Clone, Copy)]
pub struct ComposerView {
    pub area: Rect,
    pub width: usize,
    pub first_row: usize,
    pub cursor: Option<(u16, u16)>,
}

pub struct ReadyNotices {
    pub items: Vec<(crate::matrix::Notice, crate::notify::NotifyIcon)>,
    pub mode: crate::notify::NotifyMode,
    pub preview: bool,
    /// Reminders that came due: shown under a title and text of their own.
    pub reminders: Vec<(crate::notify::DueReminder, crate::notify::NotifyIcon)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UploadBar {
    Percent(u8),
    Indeterminate,
}

pub struct App {
    pub(crate) platform: crate::platform::Platform,
    /// A login by the browser can be offered (not on a page on plain http elsewhere than
    /// this machine: see [`Self::set_browser_login_offered`]).
    browser_login: bool,
    /// Whether the engine draws the one-row phone key bar (`ui::keybar`). Off in the
    /// terminal and on desktop browsers so their layout stays byte-identical.
    pub(crate) key_bar: bool,
    /// Whether the browser reports a coarse primary pointer (phone/tablet touch screen).
    /// Separate from `key_bar` (which can be forced on desktop via `mr.keybar=always`).
    pub(crate) coarse_pointer: bool,
    /// Active `Ctrl`/`Alt` latch state for the phone key bar.
    pub(crate) key_bar_latch: crate::keybar::ModifierLatch,
    /// Optional sanitized preview commit hash from the browser page's `<meta name="preview">`.
    preview_commit: Option<String>,
    /// Current browser service-worker update state mirrored into the status line.
    pub(crate) update_banner: UpdateBanner,
    /// Persistent browser page-level note (e.g. missing Web Locks or broken config fallback).
    pub(crate) page_note: Option<&'static str>,
    /// Validated local crash note loaded from a previous run (`last-crash.txt` / `mr.crash_note`).
    pub(crate) crash_note: Option<crate::crash::CrashNote>,
    /// User dismissed the crash-note status pill for this session while keeping the note file.
    pub(crate) crash_pill_hidden: bool,
    /// The worker could not save the session's refreshed tokens and tries again: said in
    /// the status line until a save works ([`MatrixEvent::SessionSaved`]).
    pub(crate) session_unsaved: bool,
    /// How many stores set aside at earlier logins of this account are kept here: a
    /// logout deletes them, and its confirmation says so ([`MatrixEvent::EarlierStores`]).
    pub(crate) earlier_stores: usize,
    /// True when `crash_note` came from a worker crash during this run (rather than a prior run).
    pub(crate) crash_note_this_run: bool,
    /// True only when running in `--demo` mode (no Matrix account/worker); never flips to
    /// `true` when a live worker crashes or restarts (`H1`).
    is_demo: bool,
    /// True while the worker is in `run_active_session`'s 5-second error retry backoff (`M2`).
    session_restarting: bool,
    /// The worker's session unwinds from a panic (`MatrixEvent::WorkerCrashing`): the
    /// answers that sends were not sent are left to the crash's rescue, which gives all
    /// back at once, until the crash is told.
    worker_crashing: bool,
    /// What the crashing worker was sending, and of which it is not known whether it went.
    crash_unsure: Vec<&'static str>,
    /// What went out past the send queue and may be at the server although it failed.
    direct_retries: direct_retry::DirectRetries,
    /// Current lifecycle state of the background Matrix worker (`A4-1`).
    pub(crate) worker_state: WorkerState,
    /// Set once a worker crash occurs so the next `LoggedIn` always runs restart recovery.
    worker_restarted: bool,
    /// Set when the user clicks `[ Restart ]` or invokes `Action::RestartWorker`.
    worker_restart_requested: bool,
    /// Cancellable background filesystem queries (`/upload`, key export/import stat checks).
    fs_queries: fs_query::FsQueryState,
    /// Monotonic generation bumped whenever a modal opens, closes, or is replaced so late
    /// modal-scoped background filesystem replies never apply to a reopened modal, nor a
    /// question to a window it was not asked in ([`question`]).
    modal_gen: u64,
    /// Until when an Enter is still the one that opened or closed a window, or moved the focus
    /// ([`held`]).
    enter_moved: Option<Instant>,
    /// The key that opened or closed a window, or moved the focus, as it was pressed last
    /// ([`Self::note_moved`]). (Of Enter, [`Self::enter_moved`] knows it.)
    moved_by: Option<(KeyCode, KeyModifiers)>,
    /// What the last key or click asked, for the same to answer (see `held`).
    asked: Option<held::Asked>,
    /// What the user's clicks asked (see `twice`).
    clicks: twice::Clicks,
    /// What the open window asks to be pressed again (see `question`).
    asking: question::Asking,
    /// Bounded queue of `(request_id, active text target)` pairs recorded when async
    /// `OsRequest::ReadClipboard { id }` calls were issued, so late or out-of-order
    /// clipboard reads are matched by ID, never mis-paired after a dropped/hung read,
    /// and cleared when the asking modal closes or the user logs out.
    pending_pastes: std::collections::VecDeque<(u64, text_field::PasteTarget)>,
    next_paste_id: u64,
    pub(crate) rooms: Vec<Room>,
    pub(crate) active: usize,
    pub(crate) focus: Pane,
    pub(crate) sidebar: SidebarState,
    pub(crate) timeline: TimelineState,
    pub(crate) composer: Composer,
    pub(crate) compose_mode: ComposeMode,
    pub(crate) composer_view: ComposerView,
    pub(crate) help_open: bool,
    /// Where the help is scrolled to, where it does not fit the window.
    pub(crate) help_lines: crate::scroll::Text,
    /// A popup that takes all input while it is open.
    pub(crate) modal: Option<Modal>,
    /// `None` in demo mode.
    matrix: Option<MatrixHandle>,
    pub(crate) sync: Option<SyncStatus>,
    /// The sync's last failure in this session.
    pub(crate) sync_trouble: Option<crate::matrix::SyncTrouble>,
    pub(crate) user_id: Option<String>,
    pub(crate) own_profile: Option<crate::matrix::OwnProfile>,
    user_info_requests: u64,
    recovery_prompted: bool,
    /// This device needs the recovery key, and the popup that asks for it has not opened
    /// yet: it waits for a pause in the typing (`recovery_prompt_tick`).
    recovery_due: bool,
    /// Counts timeline requests; see `request_timeline`.
    generation: u64,
    /// Monotonic allocator shared by live timeline opens and speculative `/context` jumps.
    next_gen: u64,
    /// The open room was picked by the app, not by the user.
    auto_opened: bool,
    /// Whether the topmost room may still take the place of the first one the app picked
    /// (see `first_room`).
    first_room: first_room::FirstRoom,
    /// The room to pick with the first list of rooms, if it is in it (see
    /// `set_reopen_room`).
    reopen_room: Option<String>,
    /// No chat is open: the user closed it (see `close_chat`). `active` then only
    /// remembers the room that was left, for the room list's cursor; nothing treats
    /// it as open (see `open_index`).
    chat_closed: bool,
    /// The `esc_closes_chat` setting: `Esc` in the composer, with nothing left to
    /// cancel, closes the chat.
    pub(crate) esc_closes_chat: bool,
    /// The `rooms_bar` setting: with the room list out of sight, a line above the
    /// chat that leads back to it and shows the rooms with new notifications.
    pub(crate) rooms_bar: bool,
    /// The room the "newest room with notifications" key opened last, while it is
    /// still the open one: the key goes on from there (see `open_active_room`).
    active_from: Option<String>,
    /// The room a click on `@N` opened last, while it is still open: cycling goes on
    /// from there even before the server clears its mention count.
    mention_from: Option<String>,
    /// Most recently visited room IDs, bounded at 32 entries, most recent at the back.
    room_history: Vec<String>,
    /// False while the terminal window is in the background.
    window_focused: bool,
    /// When the terminal window went to the background, while it is there.
    focus_lost_at: Option<Instant>,
    /// Both clocks at the last tick, to tell a sleep of the machine or a stop of the app
    /// ([`Self::clock_tick`]).
    clock_seen: Option<(Instant, crate::time::SystemTime)>,
    /// The draft that was in the composer when an edit started.
    edit_stash: Option<String>,
    /// When we last told the room we are typing, if we did.
    typing_sent: Option<Instant>,
    /// The composer as the input being handled found it ([`Self::composer_mark`]): a
    /// typing notice goes out only for text that input changed, never for text put back
    /// (a discarded message, the editor's) nor for the draft another conversation brings
    /// along. `None` outside input, and once text was put back.
    typing_from: Option<(u64, u64)>,
    /// Where the user's last input left the keys (`typed`).
    keys_went: Option<typed::KeysWent>,
    /// When the app last took a text field away by itself: the key bar rests for a moment
    /// ([`Self::key_bar_rests`]).
    field_taken: Option<Instant>,
    /// An edit went nowhere, or the app changed the text in the message box by itself; and
    /// where the keys went when [`Self::take_field_stale`] was asked last.
    field_stale: bool,
    field_place: Option<typed::Place>,
    pub(crate) typing_notices: bool,
    pub(crate) read_receipts: bool,
    /// No notifications for now, whatever the mode says.
    pub(crate) do_not_disturb: bool,
    /// The `window_title` setting: the unread count in the terminal's title (see
    /// `title`); the event loop applies changes to the terminal.
    pub(crate) window_title: bool,
    /// The title as last written; `None` before the first and after the terminal was
    /// handed back.
    title_written: Option<String>,
    /// What the app learned about where it runs, for the doctor's report.
    pub(crate) found: doctor::Found,
    /// Show who has read up to where (the `read_markers` setting).
    pub(crate) read_markers: bool,
    /// Pictures are sent without their metadata (the `remove_picture_metadata` setting;
    /// see [`App::picture_metadata`]).
    pub(crate) remove_picture_metadata: bool,
    /// Fetch three months of history for search (the `search_history` setting).
    pub(crate) search_history: bool,
    /// How far that fetch has got, as the worker said; shown in the search box.
    pub(crate) history_run: crate::matrix::HistoryRun,
    /// Whether clicks go to the app; the event loop applies changes to the terminal.
    pub(crate) mouse: bool,
    /// Text on its way to the system clipboard; the event loop sends it. It may be a
    /// recovery key: wiped from memory once sent, replaced, or dropped.
    pub(crate) pending_copy: Option<zeroize::Zeroizing<String>>,
    /// How notifications are shown, and the mode to return to when switched back on.
    pub(crate) notify_mode: crate::notify::NotifyMode,
    notify_mode_on: crate::notify::NotifyMode,
    /// What `auto` notifications are here, as the probes said at start: the desktop's
    /// or the terminal's.
    notify_auto: crate::notify::NotifyMode,
    /// What the browser said about showing notifications (`Platform::Browser` only).
    pub(crate) notification_permission: crate::notify::NotificationPermission,
    notification_preview: bool,
    /// Notifications made from a risen unread count, waiting to see whether a
    /// detailed one arrives for the same room; and when each room last got one, a
    /// detailed one and one of the count.
    count_notices: Vec<(Instant, crate::matrix::Notice)>,
    detailed_notices: std::collections::HashMap<String, Instant>,
    counted_notices: std::collections::HashMap<String, Instant>,
    /// Two lines per room in the room list, the second with the latest message.
    pub(crate) room_previews: bool,
    /// For which rooms the homeserver is asked to preview links (off by default).
    pub(crate) link_previews: crate::config::LinkPreviews,
    /// How the date beside the time of a message from an earlier day is written.
    pub(crate) date_style: crate::dates::DateStyle,
    /// User-selected skin tone applied live to quick reactions, recent emoji, and the grid.
    pub(crate) skin_tone: crate::emoji::SkinTone,
    /// The setting "Big emoji": see `ui::jumbo`.
    pub(crate) big_emoji: bool,
    /// The setting "Animated pictures": see `images::animation`.
    pub(crate) animated_images: crate::config::AnimatedImages,
    /// Optional validated `quick_reactions` override from `config.toml` (`None` = default 7).
    pub(crate) quick_reactions_config: Option<Vec<String>>,
    /// Today, as the dates and the day lines were last laid out with; looked at again
    /// on every tick, so that they change at midnight (see `crate::dates`).
    pub(crate) today: jiff::civil::Date,
    /// Where today comes from: the system's clock, or a test's.
    pub(crate) date_clock: crate::dates::Clock,
    /// What Enter on a phone's own keyboard, and the key bar's `↵`, do in the browser's
    /// message box (the setting "Enter on phones"; the terminal never reads it).
    pub(crate) phone_enter: crate::config::PhoneEnter,
    /// Font size in pixels in the browser (10 to 24; the terminal never reads it).
    pub(crate) text_size: u8,
    /// Opt-in browser switch `"Record voice messages"` (off by default; terminal ignores).
    pub(crate) record_voice: bool,
    /// The browser's "Notifications when closed" (Web Push), and what the server offers.
    pub(crate) push: push::PushState,
    /// Which opening of the doctor the measurements asked for belong to (each opening
    /// counts up; an answer for another is dropped).
    pub(crate) doctor_generation: u64,
    /// What the homeserver said about the links on screen.
    pub(crate) previews: crate::previews::PreviewStore,
    /// The user's spaces, and the one the room list is narrowed to (by id).
    pub(crate) spaces: Vec<crate::matrix::SpaceSummary>,
    pub(crate) space: Option<String>,
    /// Its position in `spaces`.
    space_at: Option<usize>,
    /// Rooms of the selected space, sub-spaces included.
    space_rooms: std::collections::HashSet<String>,
    /// When and for which room notifications were shown lately, to limit bursts.
    /// Opening a room clears its room id here (`None`) so its per-room cooldown ends
    /// while the timestamp remains for the global `NOTICE_WINDOW`/`NOTICE_MOST` cap.
    shown_notices: Vec<(Instant, Option<String>)>,
    /// Ask the event loop to draw the whole screen afresh instead of only what
    /// changed, after the content of a pane was swapped wholesale.
    pub(crate) repaint: bool,
    /// Between a logout (or expiry) and the next login.
    logged_out: bool,
    /// When this session's login was confirmed.
    session_started: Option<Instant>,
    /// Notifications on their way out; the event loop shows them.
    pub(crate) pending_notices: Vec<crate::matrix::Notice>,
    /// The `download_dir` setting; empty means the desktop's download folder.
    download_dir: String,
    /// The `notification_click_command` setting (see `focus`). `None` where no
    /// window is to be raised at all: the demo, and tests, which may well run
    /// inside a desktop that would obey.
    notification_click_command: Option<String>,
    /// Attachments being downloaded, and where finished ones went (by `mxc://` address).
    saving: std::collections::HashSet<String>,
    saved: std::collections::HashMap<String, PathBuf>,
    /// A large attachment the user was asked about once.
    confirm_large: Option<String>,
    /// Current colour scheme (`Dark` or `Light`), resolved at startup (portal, terminal
    /// query, `COLORFGBG`) and updated live via the desktop portal.
    pub(crate) color_scheme: ColorScheme,
    /// Base `theme` setting from config (used when unpaired, or as fallback for an
    /// unset slot).
    base_theme: String,
    /// Paired theme overrides for dark and light modes, if configured.
    theme_dark: Option<String>,
    theme_light: Option<String>,
    /// The theme the user asked for, which may not exist yet (a generator may still
    /// have to write it).
    wanted_theme: String,
    /// The configuration is the storage's, to write changed settings to and to
    /// notice a changed `theme` setting in. Not in the demo, which changes nothing
    /// for good.
    pub(crate) config_stored: bool,
    /// The `theme`, `theme_dark`, and `theme_light` settings as last read from the
    /// configuration.
    config_theme: String,
    config_theme_dark: Option<String>,
    config_theme_light: Option<String>,
    /// Bumped whenever a theme is loaded.
    pub(crate) theme_rev: u64,
    /// Bumped whenever the open room's messages change, to invalidate `row_cache`.
    pub(crate) timeline_rev: u64,
    pub(crate) row_cache: Option<crate::ui::RowCache>,
    /// Encryption status and device verification.
    pub(crate) verify: crate::verify::VerifyState,
    pub(crate) theme: Theme,
    theme_names: Vec<String>,
    truecolor: bool,
    /// The user asked for no colours (`NO_COLOR`): every theme is shown without them.
    no_color: bool,
    pub(crate) hits: HitMap,
    dragging_splitter: bool,
    pub(crate) toast: Option<(String, Instant)>,
    /// Set by `ui::status::draw` when the current toast was rendered truncated with `…`
    /// (and is therefore tappable for the full text), extending its lifetime to
    /// [`TOAST_LONG_TIME`].
    pub(crate) toast_truncated: bool,
    pub(crate) toast_room: Option<(String, Instant)>,
    /// Said as a toast while the user was typing or in another window, and to be said again
    /// in windows that stay, at the next pause ([`App::tell_until_read`]).
    pub(crate) tell_later: std::collections::VecDeque<String>,
    pub(crate) screen: Rect,
    pub(crate) should_quit: bool,
    pub(crate) suspend_requested: bool,
    /// Set by `Action::ComposeInEditor`: the run loop hands the terminal to the editor.
    pub(crate) editor_request: Option<crate::editor::Request>,
    pub(crate) dirty: bool,
    /// Pictures: the cache and the viewer.
    pub(crate) images: crate::images::ImageStore,
    /// The thread shown in place of the room's messages, and thread drafts.
    pub(crate) threads: thread::Threads,
    /// Files waiting in the composer to be sent.
    pub(crate) attach: attach::AttachState,
    /// Big files of ours on their way in the browser, around the send queue.
    pub(crate) big_uploads: big_upload::BigUploads,
    /// What waited to be sent when an earlier session ended.
    pub(crate) waited: waited::ToTell,
    /// What waits to be sent now, in whichever room.
    pub(crate) queued: queued::Seen,
    /// What waits before it is in the send queue, for longer than a moment.
    pub(crate) sends_wait: sends_wait::SendsWait,
    /// Changes of messages that the worker has, or that were not sent.
    edits: edits_out::EditsOut,
    /// What of the unsent text is in the store, to have it back after a restart.
    drafts: drafts::Drafts,
    /// Offline drafts held outside `Drafts` so session resets (`NeedReauth`, `NeedLogin`,
    /// `Blocked`) never drop unsent text; only explicit user logout clears them.
    offline_drafts: drafts::OfflineDrafts,
    /// True only after an explicit user logout (cleared on the next `LoggedIn`); unlike
    /// `logged_out`, this stays false across `NeedReauth`/`NeedLogin`/`Blocked`.
    explicit_logout: bool,
    /// Account ID waiting for the terminal shell to load and flush `pending-drafts.json`
    /// once `LoggedIn` arrives (so the file is never touched before `LoggedIn`).
    #[cfg(not(target_family = "wasm"))]
    pending_drafts_load_user: Option<String>,
    /// Set on explicit logout so the terminal shell removes `pending-drafts.json` and any
    /// set-aside or half-written siblings immediately.
    #[cfg(not(target_family = "wasm"))]
    pending_drafts_remove_requested: bool,
    /// The "new" line of the open room, and rooms marked as unread by hand.
    unread: unread::Unread,
    /// Composer completions and tracked mentions/room links.
    pub(crate) complete: complete::CompleteState,
    /// Joining, creating and leaving rooms.
    manage: rooms::ManageState,
    /// Rooms replaced by others: left out of the list, and the way between them.
    replaced: replaced::Replaced,
    /// Active key bindings and preset.
    pub(crate) keymap: Keymap,
    /// Monotonic counter for active/debounced global search requests.
    search_gen: u64,
    /// Cross-room / event jump waiting for worker `/context` load.
    pending_jump: Option<global_search::PendingJump>,
    /// Date jump waiting for worker `EventByTimestamp` lookup: `(request, room_id)`.
    pub(super) pending_date_jump: Option<(u64, String)>,
    /// Matrix link or address passed on the command line, opened once after login/rooms arrive.
    pub(crate) startup_target: Option<String>,
    /// The browser's: a room named only by a test (the opaque tag of a notification that
    /// was tapped), opened once the rooms are there, as `startup_target`.
    pub(crate) startup_room: Option<RoomTest>,
    /// Since when the target's room has been missing from a list that counts as synced.
    startup_missing_since: Option<Instant>,
    /// How long such a room is waited for: right after a login the first lists are not
    /// complete, and a room the account is in would be taken for one it is not in.
    startup_room_wait: Duration,
    /// True once at least one `MatrixEvent::Rooms` list was received in this session.
    rooms_received: bool,
    /// True once `MatrixEvent::CaughtUp` arrived in this session (or in `App::demo()`).
    ///
    /// Ordering note: `CaughtUp` can arrive before the first `MatrixEvent::Rooms`
    /// (`caught_up_at_start` emits it before the session loop, and `list_state` fires
    /// in its own `select!` branch separate from `entries` and `rooms_due`). Because
    /// the worker does not guarantee an empty `MatrixEvent::Rooms(vec![])` on a
    /// zero-room account, `initial_sync_pending()` must not wait on `rooms_received`.
    caught_up: bool,
    /// Matrix user IDs currently ignored by this account (`m.ignored_user_list`).
    pub(crate) ignored_users: std::collections::BTreeSet<String>,
    /// Monotonic counter for active/debounced user directory searches.
    pub(super) user_search_gen: u64,
    /// Deadline timer start for debounced user directory lookups in `NewPopup`.
    pub(super) user_search_debounce: Option<crate::time::Instant>,
    /// Monotonic counter for active/debounced public room directory searches.
    pub(super) dir_search_gen: u64,
    /// Deadline timer start for debounced public room directory searches in `NewPopup`.
    pub(super) dir_search_debounce: Option<crate::time::Instant>,
    /// The account's sessions and the key backup, for their popups.
    pub(crate) devices: crate::devices::DevicesState,
    /// The notification keywords popup's watch and requests (and the demo's list).
    pub(crate) keywords: crate::keywords::KeywordsState,
    /// The people in the open room whose encryption identity changed, and the
    /// answers on their way.
    pub(crate) identities: crate::identity::Identities,
    /// The messages saved for later and their reminders.
    pub(crate) bookmarks: crate::saved::SavedState,
    /// Recently used emoji kept on this device (`recent-emoji.json` / `mr.recent_emoji`).
    pub(crate) recent_emoji: crate::emoji::RecentEmoji,
    /// Custom emoji and stickers from image packs.
    pub(crate) emotes: emotes::EmoteState,
    /// Voice and audio played in here: the player, and the sound there is.
    pub(crate) audio: playback::AudioState,
    /// Videos played in the browser overlay over the chat.
    pub(crate) video: video::VideoState,
    /// Rows reserved below the overlay area on the last frame (phone key bar band), so
    /// the browser shell keeps the key bar uncovered beneath `#video-overlay`.
    pub(crate) video_bottom_rows: u16,
    /// Non-overlapping dimmed cell rectangles for the browser's single-layer backdrop
    /// overlay (`#backdrop`), populated during [`crate::ui::draw`] on `Platform::Browser`
    /// (always empty on the terminal).
    pub(crate) backdrop_dim: Vec<crate::ui::BackdropRect>,
    /// The big emoji of the frame (see `ui::jumbo`).
    pub(crate) jumbo: crate::ui::jumbo::Jumbo,
    /// Strictly disjoint cell rectangles punched out of `#avatars` via CSS
    /// `clip-path: path(evenodd, ...)` around non-dimming overlays (context menu,
    /// Quick-React Pill, completion popup, timeline corner pills) on `Platform::Browser`
    /// (always empty on the terminal or when `background_covered` is true).
    pub(crate) overlay_cutouts: Vec<crate::ui::BackdropRect>,
    /// Floating Quick-React Pill placement recorded during browser draw.
    pub(crate) browser_quick_react: Option<BrowserQuickReact>,
    /// Transcripts and translations under messages, and the programs that make them.
    notes: notes::NotesState,
    /// Archiving a room and catching up on it: the requests, and the summary command.
    collect: collect::CollectState,
    /// The gallery's list while the picture viewer shows one of its entries: it comes
    /// back when the viewer closes, and ← / → step through it meanwhile.
    gallery_behind: Option<Box<crate::gallery::GalleryPopup>>,
    /// State for stepping through pictures when the viewer was opened from a chat
    /// message (the active room's or open thread's loaded pictures, pictures only).
    timeline_viewer: Option<media::TimelineViewer>,
    /// Incoming call (`m.rtc.notification`) currently ringing.
    pub(crate) ringing_call: Option<crate::matrix::RingingCall>,
    /// What the machine has (colours, programs, SSH), asked of the shell's probes at
    /// start and when a setting changes what is to be found.
    probes: Box<dyn Probes>,
    /// What the desktop is asked to do; the event loop takes it.
    os_requests: Vec<OsRequest>,
    /// Where the configuration, the user's themes, the kept notes and the saved
    /// messages are kept: the shell's, read and written by key.
    storage: Box<dyn Storage>,
}

/// Hand-written: the app holds everything private there is (messages, drafts, ids,
/// names, paths, the clipboard's text). Only the shape of its state is shown; the
/// parts it shows have redacted `Debug`s of their own.
impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("rooms", &self.rooms.len())
            .field("active", &self.active)
            .field("chat_closed", &self.chat_closed)
            .field("focus", &self.focus)
            .field("sidebar", &self.sidebar)
            .field("timeline", &self.timeline)
            .field("composer", &self.composer)
            .field("compose_mode", &self.compose_mode)
            .field("help_open", &self.help_open)
            .field("modal", &self.modal)
            .field("asking", &self.asking)
            .field("gallery_behind", &self.gallery_behind)
            .field("timeline_viewer", &self.timeline_viewer)
            .field("connected", &self.worker_live())
            .field("sync", &self.sync)
            .field("logged_in", &self.user_id.is_some())
            .field("own_profile", &self.own_profile)
            .field("generation", &self.generation)
            .field("window_focused", &self.window_focused)
            .field("edit_stash", &self.edit_stash.is_some())
            .field("pending_copy", &self.pending_copy.is_some())
            .field("window_title", &self.window_title)
            .field("rooms_bar", &self.rooms_bar)
            .field("active_from", &self.active_from.is_some())
            .field("mention_from", &self.mention_from.is_some())
            .field("room_history", &self.room_history.len())
            .field("title_written", &self.title_written)
            .field("found", &self.found)
            .field("platform", &self.platform)
            .field("preview_commit", &self.preview_commit.is_some())
            .field("update_banner", &self.update_banner)
            .field("page_note", &self.page_note.is_some())
            .field("crash_note", &self.crash_note.is_some())
            .field("session_unsaved", &self.session_unsaved)
            .field("earlier_stores", &self.earlier_stores)
            .field("is_demo", &self.is_demo())
            .field("session_restarting", &self.session_restarting)
            .field("worker_state", &self.worker_state)
            .field("fs_queries", &self.fs_queries)
            .field("notify_mode", &self.notify_mode)
            .field("notify_auto", &self.notify_auto)
            .field("notification_permission", &self.notification_permission)
            .field("pending_notices", &self.pending_notices.len())
            .field("link_previews", &self.link_previews)
            .field("date_style", &self.date_style)
            .field(
                "skin_tone_set",
                &(self.skin_tone != crate::emoji::SkinTone::Default),
            )
            .field("big_emoji", &self.big_emoji)
            .field("animated_images", &self.animated_images)
            .field(
                "quick_reactions_custom",
                &self.quick_reactions_config.is_some(),
            )
            .field("phone_enter", &self.phone_enter)
            .field("text_size", &self.text_size)
            .field("doctor_generation", &self.doctor_generation)
            .field("previews", &self.previews)
            .field("spaces", &self.spaces.len())
            .field("space", &self.space_at)
            .field("logged_out", &self.logged_out)
            .field("explicit_logout", &self.explicit_logout)
            .field("offline_drafts", &self.offline_drafts)
            .field("waited", &self.waited)
            .field("queued", &self.queued)
            .field("saving", &self.saving.len())
            .field("saved", &self.saved.len())
            .field("color_scheme", &self.color_scheme)
            .field("theme_rev", &self.theme_rev)
            .field("timeline_rev", &self.timeline_rev)
            .field("row_cache", &self.row_cache)
            .field("verify", &self.verify)
            .field("toast", &self.toast.is_some())
            .field("screen", &self.screen)
            .field("editor_request", &self.editor_request.is_some())
            .field("images", &self.images)
            .field("overlay_cutouts", &self.overlay_cutouts.len())
            .field("threads", &self.threads)
            .field("attach", &self.attach)
            .field("big_uploads", &self.big_uploads)
            .field("drafts", &self.drafts)
            .field("unread", &self.unread)
            .field("complete", &self.complete)
            .field("manage", &self.manage)
            .field("replaced", &self.replaced)
            .field("pending_jump", &self.pending_jump)
            .field("pending_date_jump", &self.pending_date_jump.is_some())
            .field("startup_target", &self.startup_target.is_some())
            .field("startup_room", &self.startup_room.is_some())
            .field("push", &self.push)
            .field("ignored_users", &self.ignored_users.len())
            .field("devices", &self.devices)
            .field("keywords", &self.keywords)
            .field("identities", &self.identities)
            .field("bookmarks", &self.bookmarks)
            .field("recent_emoji", &self.recent_emoji)
            .field("emotes", &self.emotes)
            .field("audio", &self.audio)
            .field("notes", &self.notes)
            .field("collect", &self.collect)
            .field("ringing_call", &self.ringing_call)
            .field("os_requests", &self.os_requests)
            .finish_non_exhaustive()
    }
}

/// Shared 250 ms search debounce window used by directory & user lookups.
pub(super) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);

/// Advances a search generation counter and clears any pending debounce timer,
/// returning `(next_generation, had_pending_debounce)`.
pub(super) fn bump_search_gen(counter: &mut u64, debounce: &mut Option<Instant>) -> (u64, bool) {
    *counter = counter.wrapping_add(1);
    (*counter, debounce.take().is_some())
}

/// Converts a search debounce start timestamp into its deadline.
pub(super) fn search_debounce_deadline(debounce: Option<Instant>) -> Option<Instant> {
    debounce.map(|at| at + SEARCH_DEBOUNCE)
}

/// Clears and returns `true` when a search debounce deadline has elapsed.
pub(super) fn take_due_search_debounce(debounce: &mut Option<Instant>) -> bool {
    if debounce.is_some_and(|at| at.elapsed() >= SEARCH_DEBOUNCE) {
        *debounce = None;
        true
    } else {
        false
    }
}

impl App {
    /// With `matrix` the app shows the account's rooms; without, built-in demo data.
    #[cfg(test)]
    pub(crate) fn new(config: &Config, themes_dir: PathBuf, matrix: Option<MatrixHandle>) -> Self {
        let probes = Box::new(crate::probes::TestProbes::default());
        let storage = Box::new(crate::storage::FsStorage::default().with_themes(themes_dir));
        let mut app = Self::new_in_scheme(config, storage, probes, matrix, ColorScheme::Dark);
        // A click on a notice asks for no window to be raised: the tests that look at
        // the desktop requests see only what they cause.
        app.notification_click_command = None;
        // Nor do they depend on the players and recorders the machine has, or on
        // running over SSH.
        app.audio = playback::AudioState::default();
        app
    }

    pub fn new_in_scheme(
        config: &Config,
        storage: Box<dyn Storage>,
        probes: Box<dyn Probes>,
        matrix: Option<MatrixHandle>,
        color_scheme: ColorScheme,
    ) -> Self {
        let truecolor = probes.truecolor();
        // The theme to start in, read once; the default one only when it cannot be.
        let (dark, light) = config.paired_themes();
        let initial = desired_theme_for(
            color_scheme,
            dark.as_deref(),
            light.as_deref(),
            &config.theme,
        );
        #[expect(
            clippy::expect_used,
            reason = "DEFAULT_THEME names a built-in theme (`theme::tests` load it)"
        )]
        let (theme, failed) = match Theme::load(&initial, storage.as_ref()) {
            Ok(theme) => (theme, None),
            Err(err) => (
                Theme::builtin(DEFAULT_THEME).expect("default theme"),
                Some(err),
            ),
        };
        // The demo's rooms only for the demo: a session's come from the worker.
        let rooms = if matrix.is_some() {
            Vec::new()
        } else {
            demo_rooms()
        };
        let mut app = Self::with_theme(theme, rooms, config, probes, storage);
        app.is_demo = matrix.is_none();
        if matrix.is_some() {
            app.sync = Some(SyncStatus::Connecting);
        }
        app.matrix = matrix;
        app.truecolor = truecolor;
        app.no_color = app.probes.no_color();
        app.theme_names = Theme::available(app.storage.as_ref());
        app.found.image_mode = config.images;
        app.found.secret_store = config.secret_store;
        app.found.ignored_settings = config.ignored.clone();
        app.audio = playback::AudioState::new(
            app.probes.as_ref(),
            &config.audio_player,
            &config.audio_recorder,
            config.audio_speed,
        );
        app.notes = notes::NotesState::new(config, app.probes.as_ref());
        app.collect
            .set_summary_setting(&config.summary_command, app.probes.as_ref());
        app.notification_click_command = Some(config.notification_click_command.clone());
        app.notify_auto = app.probes.notify_auto();
        app.color_scheme = color_scheme;
        app.base_theme = config.theme.clone();
        app.theme_dark = dark.clone();
        app.theme_light = light.clone();
        app.config_theme = config.theme.clone();
        app.config_theme_dark = dark;
        app.config_theme_light = light;
        debug_assert_eq!(initial, app.desired_theme());
        app.wanted_theme.clone_from(&initial);
        match failed {
            None => app.adopt_theme(&initial),
            Some(err) => {
                // The default theme kept is brought down as a loaded one is (see
                // `adopt_theme`).
                if !app.truecolor {
                    app.theme.downgrade_to_256();
                }
                if app.no_color {
                    app.theme.strip_colors();
                }
                app.theme_failed(&initial, &err);
            }
        }
        // Our own setting names, nothing of the user's: fit for the log and the screen.
        let ignored = config.ignored_notice();
        if ignored.is_some() {
            tracing::warn!(settings = ?config.ignored, "values in the config not understood");
        }
        let (keymap, warnings) = Keymap::from_config(config);
        app.keymap = keymap;
        app.found.key_problems = warnings.len();
        for warning in &warnings {
            tracing::warn!(%warning, "invalid key binding in config");
        }
        // One line for both: there is room for one notice only.
        let keys = (!warnings.is_empty())
            .then(|| format!("Key bindings: {} problem(s), see the log", warnings.len()));
        let notices: Vec<String> = ignored.into_iter().chain(keys).collect();
        if !notices.is_empty() {
            app.show_toast(notices.join(" · "));
        }
        app
    }

    /// Demo data with fixed settings; also what the tests render.
    #[cfg(test)]
    pub(crate) fn demo() -> Self {
        let mut app = Self::with_theme(
            Theme::builtin(DEFAULT_THEME).expect("default theme"),
            demo_rooms(),
            &Self::demo_config(),
            Box::new(crate::probes::TestProbes::default()),
            Box::new(crate::storage::FsStorage::default()),
        );
        app.caught_up = true;
        app
    }

    /// The settings of [`Self::demo`]: the defaults, but for what is named here.
    #[cfg(any(test, feature = "fuzzing"))]
    fn demo_config() -> Config {
        Config {
            // One line a room: most of the screens the tests look at have the list in them.
            room_previews: false,
            // Not the machine's own folder, so screens look the same everywhere.
            download_dir: "~/Downloads".to_owned(),
            ..Config::default()
        }
    }

    /// The app in `theme` with the plain values of `config`. What of it needs the machine
    /// (programs, themes, keys) is [`Self::new_in_scheme`]'s.
    fn with_theme(
        theme: Theme,
        rooms: Vec<Room>,
        config: &Config,
        probes: Box<dyn Probes>,
        storage: Box<dyn Storage>,
    ) -> Self {
        use crate::notify::NotifyMode;
        let mut images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
        images.set_animated_images(config.animated_images);
        // What switching the notifications on brings back.
        let notify_mode_on = match config.notifications {
            NotifyMode::Off | NotifyMode::Auto => NotifyMode::Auto,
            on @ (NotifyMode::Desktop | NotifyMode::Terminal) => on,
        };
        Self {
            platform: crate::platform::Platform::Terminal,
            browser_login: true,
            key_bar: false,
            coarse_pointer: false,
            key_bar_latch: crate::keybar::ModifierLatch::default(),
            preview_commit: None,
            update_banner: UpdateBanner::None,
            page_note: None,
            crash_note: None,
            crash_pill_hidden: false,
            session_unsaved: false,
            earlier_stores: 0,
            crash_note_this_run: false,
            is_demo: true,
            session_restarting: false,
            worker_crashing: false,
            crash_unsure: Vec::new(),
            direct_retries: Default::default(),
            worker_state: WorkerState::Running,
            worker_restarted: false,
            worker_restart_requested: false,
            fs_queries: fs_query::FsQueryState::default(),
            modal_gen: 0,
            enter_moved: None,
            moved_by: None,
            asked: None,
            clicks: twice::Clicks::default(),
            asking: question::Asking::default(),
            pending_pastes: std::collections::VecDeque::new(),
            next_paste_id: 1,
            rooms,
            active: 0,
            focus: Pane::Composer,
            sidebar: SidebarState {
                width: config.sidebar_width,
                hidden: config.sidebar_hidden,
                ..SidebarState::default()
            },
            timeline: TimelineState::default(),
            composer: Composer::default(),
            compose_mode: ComposeMode::Normal,
            composer_view: ComposerView {
                width: 80,
                ..ComposerView::default()
            },
            help_open: false,
            help_lines: crate::scroll::Text::default(),
            modal: None,
            matrix: None,
            sync: None,
            sync_trouble: None,
            user_id: None,
            own_profile: None,
            user_info_requests: 0,
            recovery_prompted: false,
            recovery_due: false,
            generation: 0,
            next_gen: 0,
            auto_opened: true,
            first_room: Default::default(),
            reopen_room: None,
            chat_closed: false,
            esc_closes_chat: config.esc_closes_chat,
            rooms_bar: config.rooms_bar,
            active_from: None,
            mention_from: None,
            room_history: Vec::new(),
            window_focused: true,
            focus_lost_at: None,
            clock_seen: None,
            edit_stash: None,
            typing_sent: None,
            typing_from: None,
            keys_went: None,
            field_taken: None,
            field_stale: false,
            field_place: None,
            typing_notices: config.typing_notices,
            read_receipts: config.read_receipts,
            do_not_disturb: config.do_not_disturb,
            window_title: config.window_title,
            title_written: None,
            found: Default::default(),
            read_markers: config.read_markers,
            remove_picture_metadata: config.remove_picture_metadata,
            search_history: config.search_history,
            history_run: crate::matrix::HistoryRun::Off,
            mouse: config.mouse,
            pending_copy: None,
            notify_mode: config.notifications,
            notify_mode_on,
            notify_auto: crate::notify::NotifyMode::Terminal,
            notification_permission: crate::notify::NotificationPermission::Default,
            notification_preview: config.notification_preview,
            count_notices: Vec::new(),
            detailed_notices: Default::default(),
            counted_notices: Default::default(),
            room_previews: config.room_previews,
            link_previews: config.link_previews,
            date_style: config.date_style,
            skin_tone: config.skin_tone,
            big_emoji: config.big_emoji,
            animated_images: config.animated_images,
            quick_reactions_config: config.quick_reactions.clone(),
            today: crate::dates::Clock::System.today(),
            date_clock: crate::dates::Clock::System,
            phone_enter: config.phone_enter,
            text_size: config
                .text_size
                .clamp(crate::config::TEXT_SIZE_MIN, crate::config::TEXT_SIZE_MAX),
            record_voice: config.record_voice,
            push: push::PushState::new(config.push_when_closed),
            doctor_generation: 0,
            previews: crate::previews::PreviewStore::default(),
            spaces: Vec::new(),
            space: None,
            space_at: None,
            space_rooms: Default::default(),
            shown_notices: Vec::new(),
            repaint: false,
            logged_out: false,
            session_started: None,
            pending_notices: Vec::new(),
            download_dir: config.download_dir.clone(),
            notification_click_command: None,
            saving: Default::default(),
            saved: Default::default(),
            confirm_large: None,
            color_scheme: ColorScheme::Dark,
            base_theme: DEFAULT_THEME.to_owned(),
            theme_dark: None,
            theme_light: None,
            wanted_theme: DEFAULT_THEME.to_owned(),
            config_stored: false,
            config_theme: String::new(),
            config_theme_dark: None,
            config_theme_light: None,
            theme_rev: 0,
            timeline_rev: 0,
            row_cache: None,
            verify: Default::default(),
            theme,
            theme_names: Theme::builtin_names(),
            truecolor: true,
            no_color: false,
            hits: HitMap::default(),
            dragging_splitter: false,
            toast: None,
            toast_truncated: false,
            toast_room: None,
            tell_later: Default::default(),
            screen: Rect::default(),
            should_quit: false,
            suspend_requested: false,
            editor_request: None,
            dirty: true,
            images,
            threads: Default::default(),
            attach: Default::default(),
            big_uploads: Default::default(),
            waited: Default::default(),
            queued: Default::default(),
            sends_wait: Default::default(),
            edits: Default::default(),
            drafts: Default::default(),
            offline_drafts: Default::default(),
            explicit_logout: false,
            #[cfg(not(target_family = "wasm"))]
            pending_drafts_load_user: None,
            #[cfg(not(target_family = "wasm"))]
            pending_drafts_remove_requested: false,
            unread: Default::default(),
            complete: Default::default(),
            manage: Default::default(),
            replaced: Default::default(),
            keymap: Keymap::default(),
            search_gen: 0,
            pending_jump: None,
            pending_date_jump: None,
            startup_target: None,
            startup_room: None,
            startup_missing_since: None,
            startup_room_wait: if cfg!(test) {
                Duration::ZERO
            } else {
                Duration::from_secs(4)
            },
            rooms_received: false,
            caught_up: false,
            ignored_users: std::collections::BTreeSet::new(),
            user_search_gen: 0,
            user_search_debounce: None,
            dir_search_gen: 0,
            dir_search_debounce: None,
            devices: Default::default(),
            keywords: Default::default(),
            identities: Default::default(),
            bookmarks: Default::default(),
            recent_emoji: Default::default(),
            emotes: Default::default(),
            audio: Default::default(),
            video: Default::default(),
            video_bottom_rows: 0,
            backdrop_dim: Vec::new(),
            jumbo: Default::default(),
            overlay_cutouts: Vec::new(),
            browser_quick_react: None,
            notes: Default::default(),
            collect: Default::default(),
            gallery_behind: None,
            timeline_viewer: None,
            ringing_call: None,
            probes,
            os_requests: Vec::new(),
            storage,
        }
    }

    // ----- derived views -------------------------------------------------------------

    /// Rooms that pass the filter, in the order the sidebar shows them.
    pub(crate) fn visible_rooms(&self) -> Vec<usize> {
        let needle = (!self.sidebar.filter.is_empty()).then(|| self.sidebar.filter.to_lowercase());
        let open = self.open_index();
        let mut out = Vec::with_capacity(if needle.is_none() {
            self.rooms.len()
        } else {
            0
        });
        let mut lower_buf = String::new();
        for kind in RoomKind::SECTIONS {
            for (i, room) in self.rooms.iter().enumerate() {
                if room.kind != kind {
                    continue;
                }
                // Invitations and pending knocks are shown in every space: they belong to none yet.
                if self.space.is_some()
                    && !room.is_pending()
                    && !self.space_rooms.contains(&room.id)
                {
                    continue;
                }
                // The open room stays in the list whatever the quick filters say.
                if Some(i) != open
                    && ((self.sidebar.unread_only && !room.shows_unread())
                        || (self.sidebar.people_only && !room.direct))
                {
                    continue;
                }
                if let Some(needle) = &needle {
                    lower_buf.clear();
                    if room.name.is_ascii() {
                        lower_buf.push_str(&room.name);
                        lower_buf.make_ascii_lowercase();
                    } else {
                        lower_buf.push_str(&room.name.to_lowercase());
                    }
                    if !lower_buf.contains(needle.as_str()) {
                        continue;
                    }
                }
                out.push(i);
            }
        }
        out
    }

    pub(crate) fn sidebar_rows(&self) -> Vec<SideRow> {
        let mut rows = Vec::new();
        let mut section = None;
        for index in self.visible_rooms() {
            let kind = self.rooms[index].kind;
            if section != Some(kind) {
                section = Some(kind);
                rows.push(SideRow::Section(kind));
            }
            rows.push(SideRow::Room(index));
            if self.room_previews {
                rows.push(SideRow::Preview(index));
            }
        }
        rows
    }

    /// The room under the sidebar's keyboard cursor.
    pub(crate) fn cursor_room(&self) -> Option<usize> {
        let visible = self.visible_rooms();
        visible
            .get(self.sidebar.cursor.min(visible.len().saturating_sub(1)))
            .copied()
    }

    /// Where the open room is in `rooms`. `None` when there are no rooms (before the
    /// first sync) and while no chat is open. Everything that means "the open room"
    /// asks here (or `room`), never `active` itself.
    pub(crate) fn open_index(&self) -> Option<usize> {
        (!self.chat_closed && self.active < self.rooms.len()).then_some(self.active)
    }

    /// The open room. `None` when there are no rooms (before the first sync) and
    /// while no chat is open.
    pub(crate) fn room(&self) -> Option<&Room> {
        self.open_index().and_then(|index| self.rooms.get(index))
    }

    /// Aggregate progress across active outgoing file/image/audio uploads, and the
    /// index of the first room with an active upload.
    pub(crate) fn upload_progress(&self) -> Option<(UploadBar, Option<usize>)> {
        let mut first_room = None;
        let mut any = false;
        let mut sent_sum = 0u128;
        let mut total_sum = 0u128;
        let mut consider = |room_idx: Option<usize>, m: &Message| {
            // A big file's stand-in: counted below, in whichever room it goes to.
            if m.state == SendState::Sending
                && m.local.is_none()
                && (m.upload.is_some() || m.file.is_some() || m.image.is_some())
            {
                first_room = first_room.or(room_idx);
                any = true;
                if let Some((sent, total)) = m.upload
                    && total > 0
                {
                    sent_sum += u128::from(sent.min(total));
                    total_sum += u128::from(total);
                }
            }
        };
        for (idx, room) in self.rooms.iter().enumerate() {
            for m in &room.messages {
                consider(Some(idx), m);
            }
        }
        if let Some(thread) = &self.threads.open {
            let room_idx = self.open_index();
            for m in thread.room_messages() {
                consider(room_idx, m);
            }
        }
        for (room_idx, upload) in self.big_upload_progress() {
            first_room = first_room.or(room_idx);
            any = true;
            if let Some((sent, total)) = upload
                && total > 0
            {
                sent_sum += u128::from(sent.min(total));
                total_sum += u128::from(total);
            }
        }
        if !any {
            return None;
        }
        let bar = match (sent_sum * 100).checked_div(total_sum) {
            Some(pct) => UploadBar::Percent(pct.min(100) as u8),
            None => UploadBar::Indeterminate,
        };
        Some((bar, first_room))
    }

    pub(super) fn click_status_upload(&mut self) {
        if let Some((_, Some(idx))) = self.upload_progress()
            && Some(idx) != self.open_index()
        {
            self.show_room(idx);
        }
    }

    /// The user closed the chat and has not opened one since: the chat area shows no
    /// room, and the room list has the focus.
    pub(crate) fn chat_closed(&self) -> bool {
        self.chat_closed
    }

    /// Whether the open chat is on the screen, with nothing over it: also what is part of it, as
    /// its call banner and its message box.
    fn chat_in_sight(&self) -> bool {
        !self.chat_closed
            && self.room_id().is_some()
            && !(crate::ui::one_pane(self, self.screen.width) && self.focus == Pane::Sidebar)
            && !self.images.viewer_open()
            && !self.video_open()
            && !self.help_open
            && self.modal.is_none()
    }

    pub(crate) fn can_open_call(&self) -> bool {
        self.ringing_call.is_some()
            || self
                .room()
                .is_some_and(|room| !room.is_pending() && room.call_participants > 0)
    }

    fn open_call(&mut self) {
        let room_id = self
            .ringing_call
            .take()
            .map(|ring| ring.room_id)
            .or_else(|| {
                self.room()
                    .filter(|room| !room.is_pending() && room.call_participants > 0)
                    .map(|room| room.id.clone())
            });
        match room_id {
            Some(room_id) => {
                if !self.is_demo() {
                    if !self.worker_live() {
                        self.show_toast("Not connected; cannot open call right now");
                        return;
                    }
                    self.send_matrix(MatrixCmd::OpenCallLink { room_id });
                }
            }
            None => self.show_toast("No call in progress"),
        }
    }

    fn decline_call(&mut self) {
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; cannot decline call right now");
            return;
        }
        let Some(ring) = self.ringing_call.take() else {
            return;
        };
        if !self.is_demo() {
            self.send_matrix(MatrixCmd::DeclineCall {
                room_id: ring.room_id,
                event_id: ring.event_id,
            });
        }
    }

    pub(crate) fn messages(&self) -> &[Message] {
        self.room().map_or(&[], |room| room.messages.as_slice())
    }

    fn messages_mut(&mut self) -> Option<&mut Vec<Message>> {
        self.timeline_rev += 1;
        let open = self.open_index()?;
        self.rooms.get_mut(open).map(|room| &mut room.messages)
    }

    // ----- state changes -------------------------------------------------------------

    /// Asks for `target` (a link, or a saved file's path) to be opened by the
    /// desktop's program for it. Best effort: the login form, for one, also shows
    /// the address to open by hand.
    pub(super) fn open_externally(&mut self, target: String) {
        self.os_requests.push(OsRequest::Open(target));
    }

    /// What the desktop is to do, for the event loop.
    pub fn take_os_requests(&mut self) -> Vec<OsRequest> {
        // What was asked of the browser's sound and recorder through their channels, in order.
        self.drain_audio_controls();
        self.drain_record_controls();
        let mut requests = std::mem::take(&mut self.os_requests);
        requests.extend(self.images.take_os_requests());
        requests
    }

    /// The session ends: of what the shell was asked and has not taken yet, only what
    /// [`OsRequest::outlives_the_session`] says is still done.
    fn forget_os_requests(&mut self) {
        // What the browser's sound and recorder are told is asked like the rest.
        self.drain_audio_controls();
        self.drain_record_controls();
        let plays = |request: &OsRequest| matches!(request, OsRequest::PlayAudio { .. });
        let was_to_play = self.os_requests.iter().any(plays);
        self.os_requests.retain(OsRequest::outlives_the_session);
        if was_to_play {
            // The page's element was readied for that sound, and stops only what it plays.
            self.release_browser_audio();
        }
    }

    // ----- what the shell decides at start, and what it carries out each turn -------

    /// Changed settings are written to the storage, and a changed `theme` setting
    /// there is noticed. Not in the demo, which changes nothing for good.
    pub fn set_config_stored(&mut self, stored: bool) {
        self.config_stored = stored;
    }

    /// The saved messages are kept in the storage, read once a session says whose
    /// they are. Not in the demo.
    pub fn set_saved_stored(&mut self, stored: bool) {
        self.bookmarks.stored = stored;
    }

    /// Whether the login screen offers a login by the browser (on by default). The
    /// browser's shell turns it off on a page on plain http elsewhere than this machine,
    /// where account services take no redirect; the login screen then says so.
    pub fn set_browser_login_offered(&mut self, offered: bool) {
        self.browser_login = offered;
    }

    /// A Matrix link or address to open once the rooms are there (the terminal's
    /// comes from the command line).
    pub fn set_startup_target(&mut self, target: Option<String>) {
        self.startup_target = target;
    }

    /// The room for which `matches` holds, to open once the rooms are there (the
    /// browser's: a tapped notification names its room only by an opaque tag).
    pub fn set_startup_room(&mut self, matches: RoomTest) {
        self.startup_room = Some(matches);
    }

    /// Whether `Shift-Enter` is told from `Enter` here (in the terminal, its keyboard
    /// protocol), for the doctor's report.
    pub fn set_keyboard_enhanced(&mut self, enhanced: bool) {
        self.found.keyboard_enhanced = Some(enhanced);
    }

    /// Whether the terminal draws text larger (kitty's text sizing protocol), as it
    /// answered at start: messages of a few emoji are drawn big there (see `ui::jumbo`).
    pub fn set_text_sizing(&mut self, sizing: bool) {
        self.found.text_sizing = Some(sizing);
    }

    /// Whether the terminal named itself, at start, as one that does not draw kitty
    /// pictures right, for the doctor's report.
    pub fn set_placeholders_broken(&mut self, broken: bool) {
        self.found.placeholders_broken = broken;
    }

    /// Sets the sanitized optional preview commit hash (trimmed, ASCII
    /// alphanumeric/`-`/`_`/`.` only, capped at 32 chars) shown in Help and Doctor.
    pub fn set_preview_commit(&mut self, commit: Option<&str>) {
        let clean = commit
            .map(str::trim)
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    .take(32)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty());
        if self.preview_commit != clean {
            self.preview_commit = clean;
            self.dirty = true;
        }
    }

    /// Version string for Help / Doctor (`"1.2.0"` or `"1.2.0 · preview <commit>"`).
    pub(crate) fn version_label(&self) -> String {
        let version = env!("CARGO_PKG_VERSION");
        match &self.preview_commit {
            Some(commit) => format!("{version} · preview {commit}"),
            None => version.to_owned(),
        }
    }

    /// App-prefixed version string (`"matrix-rat 1.2.0"` or `"matrix-rat 1.2.0 · preview <commit>"`).
    pub(crate) fn app_version_label(&self) -> String {
        format!("matrix-rat {}", self.version_label())
    }

    /// Mirrors the browser service worker's update banner into the engine's status line.
    pub fn set_update_banner(&mut self, banner: UpdateBanner) {
        if self.update_banner != banner {
            self.update_banner = banner;
            self.dirty = true;
        }
    }

    /// Sets a persistent browser page note shown on the engine's status line.
    pub fn set_page_note(&mut self, note: Option<&'static str>) {
        if self.page_note != note {
            self.page_note = note;
            self.dirty = true;
        }
    }

    /// Whether a persistent browser page note is already set.
    pub fn has_page_note(&self) -> bool {
        self.page_note.is_some()
    }

    /// What the status line says for as long as it holds: an unsaved session first
    /// (a restart could ask to log in again), then the page's note, then that messages are
    /// being fetched.
    pub(crate) fn status_note(&self) -> Option<&'static str> {
        if self.session_unsaved {
            Some(SESSION_UNSAVED)
        } else if self.page_note.is_some() {
            self.page_note
        } else {
            // May take minutes; the popup says how far it is.
            self.devices.fetching.map(|_| "fetching missed messages")
        }
    }

    /// The Reload pill: in the browser, takes the offered update, or loads the page anew
    /// when the sync keeps failing.
    fn apply_update(&mut self) {
        if !self.platform.is_browser() {
            return;
        }
        // The page that loads again would not have the recovery key that is shown, or
        // waits to be, or is being made: it is not shown again. Nor the voice message
        // recorded here, nor the message begun to somebody there is no chat with yet, nor the
        // files that wait to be sent.
        if self.recovery_holds_leaving(crate::recovery::Leave::Reload)
            || self.voice_holds_leaving(crate::recovery::Leave::Reload)
            || self.message_holds_leaving(crate::recovery::Leave::Reload)
            || self.files_hold_reload()
        {
            self.notice_asks_again();
            return;
        }
        match self.banner() {
            UpdateBanner::Offer => self.os_requests.push(OsRequest::ApplyUpdate),
            UpdateBanner::SyncReload => {
                tracing::info!("reloading the page: the sync kept failing");
                self.os_requests.push(OsRequest::Reload);
            }
            UpdateBanner::None | UpdateBanner::AfterSending | UpdateBanner::Updating => {}
        }
    }

    /// Settings > Connection: the sync's state, and its last failure in this session
    /// ("synced · last problem 07:20: store: TransactionInactiveError (4 in a row)").
    pub(crate) fn connection_text(&self) -> String {
        let state = crate::ui::sync_status_label(self.sync.as_ref()).2;
        let Some(trouble) = &self.sync_trouble else {
            return state.to_owned();
        };
        let row = if trouble.in_a_row > 1 {
            format!(" ({} in a row)", trouble.in_a_row)
        } else {
            String::new()
        };
        format!(
            "{state} · last problem {}: {}{row}",
            trouble.at, trouble.why
        )
    }

    /// What the status line offers with its Reload pill, or says about an update: the
    /// service worker's news first; else, in the browser, a reload when the sync keeps
    /// failing with what the server sends (it ended such a loop on an iPhone). Not while
    /// a reload would lose something ([`Self::reload_loses`]).
    pub(crate) fn banner(&self) -> UpdateBanner {
        if self.update_banner != UpdateBanner::None {
            return self.update_banner;
        }
        let stuck = self
            .sync_trouble
            .as_ref()
            .is_some_and(|trouble| trouble.reload);
        if self.platform.is_browser() && stuck && !self.reload_held() {
            UpdateBanner::SyncReload
        } else {
            UpdateBanner::None
        }
    }

    /// Where the app runs (`Platform::Terminal` by default). Call once right after
    /// [`Self::new_in_scheme`] and before the first event, for every new `App`, in a
    /// non-terminal shell (`Platform::Browser`). Hides actions and settings the browser
    /// cannot carry out, adjusts wording, and overrides terminal-only config fields in
    /// memory; the forced values are never written back to storage and nothing re-applies
    /// them afterwards.
    pub fn set_platform(&mut self, platform: crate::platform::Platform) {
        self.platform = platform;
        if platform.is_browser() {
            // Always on in the browser; the Mouse setting is hidden.
            self.mouse = true;
            // Search history is not fetched in the browser (no local search index).
            self.search_history = false;
            // Both `auto` and `desktop` mean the browser's notifications, with the same
            // icon resolution.
            self.notify_auto = crate::notify::NotifyMode::Desktop;
            // `terminal` notifications are not offered in the browser: treat a saved
            // `terminal` mode as `auto` (browser notifications).
            if self.notify_mode == crate::notify::NotifyMode::Terminal {
                self.notify_mode = crate::notify::NotifyMode::Auto;
            }
            if self.notify_mode_on == crate::notify::NotifyMode::Terminal {
                self.notify_mode_on = crate::notify::NotifyMode::Auto;
            }
            // `notification_click_command` is a shell command: read and ignored in the
            // browser (the empty string still lets `RaiseWindow` focus the tab).
            if let Some(command) = &mut self.notification_click_command {
                command.clear();
            }
            // Browser uses halfblocks as its fallback protocol (never terminal graphics
            // protocols like kitty); bound per-frame encodings so a screen of thumbnails
            // fills in progressively without stalling the page's single thread.
            if !matches!(
                self.images.graphics.protocol,
                Some(crate::images::Protocol::Halfblocks)
            ) {
                self.images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
            }
            self.images
                .set_encode_budget(Some(crate::images::BROWSER_ENCODE_PER_FRAME));
            self.images.set_browser_pictures(
                self.found.image_mode != crate::config::ImageMode::Halfblocks,
            );
        }
        self.images.set_platform(platform);
    }

    /// Whether Enter on a phone's own keyboard, and the key bar's `↵`, send the message
    /// (the browser's setting "Enter on phones"); the default is a new line. The browser
    /// shell reads it for the keyboard's Enter, the app itself for `↵`.
    pub fn phone_enter_sends(&self) -> bool {
        // (Not while the chat is only being made: its first message is not sent from there.)
        self.phone_enter == crate::config::PhoneEnter::Send && self.message_begun().is_none()
    }

    /// The browser font size in CSS pixels (`10..=24`, default `15`).
    pub fn text_size(&self) -> u8 {
        self.text_size
    }

    /// Steps the browser font size by `delta` CSS pixels (clamped to `10..=24`), saving
    /// `"text_size"` when it changes. Returns whether the size changed.
    pub fn step_text_size(&mut self, delta: i8) -> bool {
        if !self.platform.is_browser() {
            return false;
        }
        let next = self
            .text_size
            .saturating_add_signed(delta)
            .clamp(crate::config::TEXT_SIZE_MIN, crate::config::TEXT_SIZE_MAX);
        if next == self.text_size {
            return false;
        }
        self.text_size = next;
        self.save_setting("text_size", i64::from(self.text_size));
        self.dirty = true;
        true
    }

    /// Where the app runs.
    pub fn platform(&self) -> crate::platform::Platform {
        self.platform
    }

    /// The app is to end: the user quit, or the shell ended it.
    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// Ends the app at the shell's next turn (a signal, a closed window).
    pub fn quit(&mut self) {
        self.should_quit = true;
    }

    /// The user asked to quit (a key, the palette, a command, a menu). Quitting would
    /// throw a recovery key away unseen: one on screen is saved first, and one being
    /// made is left only when asked twice. So is a voice message recorded here and not
    /// sent, and a message begun to somebody there is no chat with yet. (The shell ending the app, by a signal or a closed window, is not held up:
    /// [`Self::quit`].)
    pub(super) fn quit_asked(&mut self) {
        if !self.recovery_holds_leaving(crate::recovery::Leave::Quit)
            && !self.voice_holds_leaving(crate::recovery::Leave::Quit)
            && !self.message_holds_leaving(crate::recovery::Leave::Quit)
        {
            self.should_quit = true;
        } else {
            self.asks_for_it_again();
        }
    }

    /// Whether something changed since the last frame, cleared by asking: the shell
    /// draws when it did.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Pointer cursor hint for fine-pointer browser hover over `#term`.
    pub fn cursor_kind_at(&self, col: u16, row: u16) -> CursorHint {
        let Some(hit) = self.hits.at(col, row) else {
            return CursorHint::Default;
        };
        match hit {
            HitId::Splitter => CursorHint::ColResize,
            HitId::ComposerText
            | HitId::Pane(Pane::Composer)
            | HitId::RoomFilter
            | HitId::Input(_) => CursorHint::Text,
            HitId::Pane(Pane::Sidebar | Pane::Timeline)
            | HitId::Backdrop
            | HitId::Overlay
            | HitId::SavedGap
            | HitId::Message(_) => CursorHint::Default,
            HitId::Field(_) => {
                if matches!(&self.modal, Some(Modal::Login(form)) if form.busy.is_some()) {
                    CursorHint::Default
                } else {
                    CursorHint::Pointer
                }
            }
            HitId::Room(_)
            | HitId::BarRoom(_)
            | HitId::Reaction(_, _)
            | HitId::Link(_, _)
            | HitId::InputLabel(_)
            | HitId::Emoji(_)
            | HitId::Setting(_, _)
            | HitId::Button(_)
            | HitId::Do(_)
            | HitId::PopupEscape
            | HitId::Image(_)
            | HitId::PlayMedia(_)
            | HitId::NoteButton(_, _)
            | HitId::CopyCode(_, _)
            | HitId::Thread(_)
            | HitId::ReplyQuote(_)
            | HitId::Attachment(_)
            | HitId::AttachmentPlay(_)
            | HitId::Palette(_)
            | HitId::GlobalSearch(_)
            | HitId::Complete(_)
            | HitId::Menu(_)
            | HitId::KeybindRow(_)
            | HitId::KeybindBtn(_)
            | HitId::IgnoredRow(_)
            | HitId::IgnoredUnignore(_)
            | HitId::ReportIgnoreToggle
            | HitId::ReportSubmit
            | HitId::UserSearchRow(_)
            | HitId::UserSearchInfo(_)
            | HitId::Sender(_)
            | HitId::UserInfoRow(_)
            | HitId::UserInfoCopy
            | HitId::UserInfoBanSubmit
            | HitId::UserInfoRoleOption(_)
            | HitId::OwnProfileSlot(_)
            | HitId::PinnedRow(_)
            | HitId::PinnedUnpin(_)
            | HitId::ReasonConfirmBtn(_)
            | HitId::Toast
            | HitId::ToastDetails
            | HitId::PollAnswer(_, _)
            | HitId::PollFormSlot(_)
            | HitId::PollFormRemove(_)
            | HitId::PollFormMaxStep(_)
            | HitId::PollVoteAnswer(_)
            | HitId::PollVoteBtn(_)
            | HitId::StickerRow(_)
            | HitId::StickerPackGlobal
            | HitId::EmojiPackGlobal(_)
            | HitId::EmojiCategory(_)
            | HitId::QuickReact(_)
            | HitId::QuickReactMore
            | HitId::DetailsFlip
            | HitId::DetailsCopy
            | HitId::DoctorCopy
            | HitId::CrashNoteView
            | HitId::CrashNoteCopy
            | HitId::CrashNoteHide
            | HitId::CrashNoteClear
            | HitId::PasteText
            | HitId::ThreadRow(_)
            | HitId::ThreadsMore
            | HitId::ThreadsMine
            | HitId::GalleryRow(_)
            | HitId::GalleryMore
            | HitId::ViewerStep(_)
            | HitId::ViewerPlay
            | HitId::Collect(_)
            | HitId::KeywordRow(_)
            | HitId::KeywordRemove(_)
            | HitId::SavedRow(_)
            | HitId::SavedRemind(_)
            | HitId::SavedRemove(_)
            | HitId::ReminderChoice(_)
            | HitId::ReminderDue
            | HitId::StatusMentions
            | HitId::StatusPlayback
            | HitId::AudioSpeed
            | HitId::StatusRecording
            | HitId::StatusUpload
            | HitId::UpdateReload
            | HitId::WorkerRestart
            | HitId::KeyBar(_)
            | HitId::ComposerSend => CursorHint::Pointer,
        }
    }

    /// Pane bucket under `(column, row)` for resetting browser wheel fractional remainders
    /// when the pointer moves between panes or into/out of a modal or help screen.
    pub fn scroll_pane_key(&self, column: u16, row: u16) -> u8 {
        if self.modal.is_some() {
            return 3;
        }
        if self.help_open {
            return 4;
        }
        match self.hits.pane_at(column, row) {
            Some(Pane::Sidebar) => 1,
            Some(Pane::Timeline) => 2,
            _ => 0,
        }
    }

    /// The screen is to be drawn again: the shell had handed it to something else.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether browser timeline layout encountered a highlightable code block while the
    /// lazy syntax pack was not yet installed (cleared on read).
    pub fn take_want_syntaxes(&self) -> bool {
        crate::highlight::take_want_syntaxes()
    }

    /// Whether the whole screen is to be drawn afresh, not only what changed, cleared
    /// by asking.
    pub fn take_repaint(&mut self) -> bool {
        std::mem::take(&mut self.repaint)
    }

    /// Text for the system clipboard, for the shell to send. It may be a recovery key:
    /// wiped from memory when the shell drops it.
    pub fn take_pending_copy(&mut self) -> Option<zeroize::Zeroizing<String>> {
        self.pending_copy.take()
    }

    /// Avatar pictures placed over cells during the last [`draw`](crate::ui::draw) frame
    /// (browser graphics mode only; always empty on the terminal).
    pub fn avatar_placements(&self) -> &[crate::images::AvatarPlacement] {
        self.images.avatar_placements()
    }

    /// Whether a cached browser avatar `id` is still held in the store (not evicted or cleared).
    pub fn has_avatar(&self, id: u64) -> bool {
        self.images.has_avatar(id)
    }

    /// Compressed image bytes and verified MIME type for an active browser avatar `id`
    /// from [`Self::avatar_placements`], or `None` if evicted or unknown. Zero-copy: the
    /// browser's `<img>` layer creates a `Blob` URL directly without PNG re-encoding.
    pub fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)> {
        self.images.avatar_bytes(id)
    }

    /// Outcome of [`OsRequest::DownscaleAvatar`] from the browser shell.
    pub fn on_browser_avatar_scaled(
        &mut self,
        id: u64,
        result: Result<(Vec<u8>, &'static str), crate::images::AvatarScaleError>,
    ) {
        if self.images.on_browser_avatar_scaled(id, result) {
            self.dirty = true;
        }
    }

    /// The browser shell failed to create or load an avatar image for `id`: drop it from
    /// active placements, keep the initial tile visible with exponential backoff
    /// (1 s -> 60 s), and redraw.
    pub fn on_browser_avatar_failed(&mut self, id: u64) {
        self.images.on_browser_avatar_failed(id);
        self.dirty = true;
    }

    /// The browser shell successfully synced avatar placement(s) for `id`, resetting
    /// any retry backoff from earlier failures.
    pub fn on_browser_avatar_succeeded(&mut self, id: u64) {
        self.images.on_browser_avatar_succeeded(id);
    }

    /// Next retry deadline for a failed browser avatar `id`, if it is currently backed off.
    pub fn avatar_retry_at(&self, id: u64) -> Option<crate::time::Instant> {
        self.images.avatar_retry_at(id)
    }

    /// Whether `id` still corresponds to an active, non-evicted, non-superseded
    /// [`OsRequest::DownscaleAvatar`] job (`images N1`).
    pub fn has_pending_avatar_rescale(&self, id: u64) -> bool {
        self.images.has_pending_avatar_rescale(id)
    }

    /// Updates measured browser cell size, device pixel ratio, and viewport CSS pixel
    /// dimensions for aspect-ratio picture layout and dynamic decode targets.
    pub fn set_browser_metrics(
        &mut self,
        cell_w: f32,
        cell_h: f32,
        dpr: f64,
        viewport_px: (f64, f64),
    ) {
        let rev_before = self.images.layout_rev;
        self.images
            .set_browser_metrics(cell_w, cell_h, dpr, viewport_px);
        if self.images.layout_rev != rev_before {
            self.dirty = true;
        }
    }

    /// Tells the app that its shell plays the pictures it is told to
    /// ([`plays`](crate::images::PicturePlacement::plays) of a placement). Until then they
    /// stand still in the browser, and nothing says that they could move.
    pub fn set_picture_animations(&mut self, on: bool) {
        self.images.set_browser_animations(on);
        self.dirty = true;
    }

    /// Mirrors `prefers-reduced-motion: reduce`: treats `Auto` like `On click` (still
    /// with `" GIF "` badge until clicked/opened). `Off` stays `Off`.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.images.set_reduced_motion(reduced);
        self.dirty = true;
    }

    /// Sets the browser's compressed-byte cap per animated picture (`10 MiB` desktop,
    /// `4 MiB` touch/coarse).
    pub fn set_browser_animation_limit(&mut self, max_bytes: u64) {
        self.images.set_browser_animation_limit(max_bytes);
        self.dirty = true;
    }

    /// The browser shell stored the compressed animation `Blob` for `anim_id`.
    pub fn on_browser_anim_stored(&mut self, anim_id: u64) {
        if self.images.on_browser_anim_stored(anim_id) {
            self.dirty = true;
        }
    }

    /// The browser shell evicted compressed animation `Blob`s for `anim_ids`.
    pub fn on_browser_anim_evicted(&mut self, anim_ids: &[u64]) {
        if self.images.on_browser_anim_evicted(anim_ids) {
            self.dirty = true;
        }
    }

    /// The browser shell refused storing `anim_id` because pinned visible GIFs fill the cache.
    pub fn on_browser_anim_no_room(&mut self, anim_id: u64) {
        if self.images.on_browser_anim_no_room(anim_id) {
            self.dirty = true;
        }
    }

    /// The browser shell's animated `<img>` fired `error` for `anim_id`: mark unplayable.
    pub fn on_browser_anim_failed(&mut self, anim_id: u64) {
        if self.images.on_browser_anim_failed(anim_id) {
            self.dirty = true;
        }
    }

    /// Real `<canvas>` message and viewer pictures placed over cells during the last
    /// [`draw`](crate::ui::draw) frame (browser only; always empty on the terminal).
    pub fn picture_placements(&self) -> &[crate::images::PicturePlacement] {
        self.images.picture_placements()
    }

    /// Non-overlapping grid cell rectangles dimmed by the browser's single-layer backdrop
    /// overlay (`#backdrop`) on the last [`draw`](crate::ui::draw) frame (browser only;
    /// always empty on the terminal or when no dimming overlay is open).
    pub fn backdrop_dim(&self) -> &[crate::ui::BackdropRect] {
        &self.backdrop_dim
    }

    /// Whether animated pictures may move in the browser, as of the last frame: not while
    /// the screen behind a popup is dimmed. The viewer's own picture stays bright while the
    /// viewer dims what is below it (on a phone the message field under the key bar), and
    /// nothing else is shown beside it then.
    pub fn pictures_may_move(&self) -> bool {
        self.backdrop_dim.is_empty()
            || self.picture_placements().iter().any(|picture| {
                matches!(picture.kind, crate::images::PictureKind::Viewer)
                    && !self.backdrop_dim.iter().any(|dim| {
                        dim.overlaps(picture.x, picture.y, picture.width, picture.height)
                    })
            })
    }

    /// The big emoji the browser's page draws over the grid, as of the last frame (empty
    /// in the terminal).
    pub fn jumbo_placements(&self) -> &[crate::ui::JumboPlacement] {
        self.jumbo.placements()
    }

    /// Strictly disjoint grid cell rectangles cut out of `#avatars` around non-dimming
    /// browser overlays on the last [`draw`](crate::ui::draw) frame (browser only; always
    /// empty on the terminal or when a dimming overlay hides the background).
    pub fn overlay_cutouts(&self) -> &[crate::ui::BackdropRect] {
        &self.overlay_cutouts
    }

    /// Decoded `ImageBitmap` dimensions `(width, height)` for an active browser picture
    /// `id` from [`Self::picture_placements`], or `None` if evicted or unknown.
    pub fn picture_bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
        self.images.picture_bitmap_size(id)
    }

    /// The browser shell failed to create or paint a `<canvas>` for picture `id`: drop
    /// it from active placements, enter exponential backoff (1 s -> 60 s) so half-blocks
    /// fall back on demand, and redraw.
    pub fn report_picture_canvas_failed(&mut self, id: u64) {
        self.images.on_browser_picture_failed(id);
        self.dirty = true;
    }

    /// The browser shell successfully synced `<canvas>` placement(s) for picture `id`,
    /// resetting any retry backoff from earlier failures.
    pub fn report_picture_canvas_ok(&mut self, id: u64) {
        self.images.on_browser_picture_succeeded(id);
    }

    /// Whether the full-window picture viewer is currently open (even if temporarily covered
    /// by Help or a popup such as the Command Palette).
    pub fn viewer_open(&self) -> bool {
        self.images.viewer_open()
    }

    /// Monotonic generation of the currently open viewer entry, or `None` when closed.
    pub fn viewer_generation(&self) -> Option<u64> {
        self.images.viewer_generation()
    }

    /// Whether the full-window picture viewer is open and topmost (not covered by Help or a
    /// modal popup), so touch pinch/pan gestures belong to the viewer.
    pub fn viewer_interactive(&self) -> bool {
        self.images.viewer_open() && self.modal.is_none() && !self.help_open
    }

    /// Whether any overlay that `Esc` dismisses (modal other than an idle, unstoppable, or
    /// login screen that asks nothing; Help; browser video overlay; picture viewer; or
    /// composer completion popup) is currently open. Used by the browser shell to keep at
    /// most one history sentinel for Android Back dismissal.
    pub fn has_dismissible_overlay(&self) -> bool {
        if let Some(modal) = &self.modal {
            return !matches!(
                modal,
                Modal::Login(form)
                    if form.cannot_stop() || (form.busy.is_none() && self.question().is_none())
            );
        }
        self.help_open || self.video_open() || self.images.viewer_open() || self.completion_open()
    }

    /// The shell could not open a link (the browser opens only web and mail links).
    pub fn on_open_refused(&mut self) {
        self.show_toast("This link cannot be opened here");
        self.dirty = true;
    }

    /// The shell could not put the text it was given on the clipboard (the browser has
    /// none on plain http, or refused).
    pub fn on_copy_failed(&mut self) {
        if let Some(Modal::UserInfo(popup)) = &mut self.modal
            && popup.notice.as_deref() == Some("Copied Matrix ID")
        {
            popup.notice = None;
        }
        self.recovery_copy_failed();
        self.show_toast("Could not copy");
        self.dirty = true;
    }

    /// The browser could not show a notification (either service worker registration failed,
    /// `navigator.serviceWorker.ready` timed out while installing, or this browser has no
    /// service worker and `new Notification` failed): reported once by the shell.
    pub fn on_notification_failed(&mut self, failure: crate::notify::NotificationFailure) {
        let text = match failure {
            crate::notify::NotificationFailure::WorkerFailed => {
                "Notifications could not start the app's worker"
            }
            crate::notify::NotificationFailure::WorkerNotReady => {
                "Notifications are not available yet; try again in a moment"
            }
            crate::notify::NotificationFailure::Unavailable => {
                "Notifications are not available in this browser"
            }
        };
        self.show_toast(text);
        self.dirty = true;
    }

    /// The room that was open when the page was loaded anew: the first list of rooms opens
    /// it instead of the topmost one. Without a word if it is not there any more.
    pub fn set_reopen_room(&mut self, room_id: String) {
        self.reopen_room = Some(room_id);
    }

    /// The room currently open in the chat pane, if any (used by the browser shell to
    /// clear that room's notifications when the user opens it).
    pub fn open_room_id(&self) -> Option<&str> {
        self.room().map(|room| room.id.as_str())
    }

    /// The room currently open at the bottom of its main timeline (not scrolled up,
    /// not detached, not viewing a thread, and not covered by a modal/help/viewer), so
    /// returning to a visible tab clears notifications only when the newest main-timeline
    /// messages are actually in view. Not one that the app may still change for another.
    pub fn open_room_at_main_bottom(&self) -> Option<&str> {
        if self.chat_closed
            || self.modal.is_some()
            || self.help_open
            || self.images.viewer_open()
            || self.video_open()
            || self.timeline.scroll != 0
            || self.timeline.detached
            || self.thread_open()
            || self.first_room_may_change()
        {
            return None;
        }
        self.room().map(|room| room.id.as_str())
    }

    /// Ends any active per-room notification cooldown (`NOTICE_PER_ROOM`) for `room_id`
    /// while preserving the entry timestamps for the global `NOTICE_WINDOW`/`NOTICE_MOST`
    /// burst limit.
    pub fn clear_room_notice_cooldown(&mut self, room_id: &str) {
        for (_, room) in &mut self.shown_notices {
            if room.as_deref() == Some(room_id) {
                *room = None;
            }
        }
    }

    /// Whether this session is ready to act on a clicked notification (either the room
    /// list has arrived from store/sync, or the session is on the login screen / logged
    /// out).
    pub fn notice_click_ready(&self) -> bool {
        self.rooms_received || self.logged_out || matches!(self.modal, Some(Modal::Login(_)))
    }

    /// Delivers text returned asynchronously by `OsRequest::ReadClipboard { id }`. Matches
    /// `id` against `pending_pastes`: an unknown/evicted/cleared `id` is wiped and dropped
    /// silently; a matched `id` whose active text target changed shows a cancellation toast;
    /// an empty clipboard shows an empty toast.
    pub fn on_clipboard_paste(&mut self, id: u64, text: String) {
        let mut text = zeroize::Zeroizing::new(text);
        let Some(pos) = self
            .pending_pastes
            .iter()
            .position(|(req_id, _)| *req_id == id)
        else {
            return;
        };
        let Some((_, expected)) = self.pending_pastes.remove(pos) else {
            return;
        };
        let current = self.current_paste_target();
        if current.as_ref() != Some(&expected) {
            self.show_toast("Paste cancelled: another field is active");
            self.dirty = true;
            return;
        }
        if expected.pastes_nothing(&text) {
            self.show_toast("The clipboard is empty");
            self.dirty = true;
            return;
        }
        // It is the paste that was asked for, as if the text had been there at once.
        self.on_event(InputEvent::Paste(std::mem::take(&mut *text)));
    }

    /// The shell could not read text from the clipboard (`OsRequest::ReadClipboard { id }`
    /// refused or unavailable on plain http). Drops silently if `id` is no longer pending.
    pub fn on_paste_failed(&mut self, id: u64) {
        let Some(pos) = self
            .pending_pastes
            .iter()
            .position(|(req_id, _)| *req_id == id)
        else {
            return;
        };
        let _ = self.pending_pastes.remove(pos);
        self.show_toast("Could not read clipboard");
        self.dirty = true;
    }

    /// Clears all pending clipboard reads if a modal that asked for one has closed or
    /// changed to a different modal.
    fn prune_pending_pastes(&mut self) {
        if self.pending_pastes.is_empty() {
            return;
        }
        let current_modal = self.modal.as_ref().map(std::mem::discriminant);
        let modal_closed = self
            .pending_pastes
            .iter()
            .any(|(_, target)| target.modal().is_some() && target.modal() != current_modal);
        if modal_closed {
            self.pending_pastes.clear();
        }
    }

    /// What the browser says about notifications now (at start, when the window gets
    /// the focus, and as the answer to the permission it was asked for). Only
    /// [`Platform::Browser`](crate::platform::Platform::Browser) asks: what waits to be
    /// shown is dropped once they are not allowed.
    pub fn on_notification_permission(
        &mut self,
        permission: crate::notify::NotificationPermission,
    ) {
        if self.notification_permission == permission {
            return;
        }
        let was = std::mem::replace(&mut self.notification_permission, permission);
        if self.platform.is_browser()
            && permission != crate::notify::NotificationPermission::Granted
        {
            self.pending_notices.clear();
            self.count_notices.clear();
            self.bookmarks.notices.clear();
            if was == crate::notify::NotificationPermission::Granted {
                self.on_push_permission_lost();
            }
        }
        self.dirty = true;
    }

    /// Whether notifications may be shown at all: natively always (the mode says), in the
    /// browser only once it has allowed them.
    pub(crate) fn notifications_allowed(&self) -> bool {
        !self.platform.is_browser()
            || self.notification_permission == crate::notify::NotificationPermission::Granted
    }

    /// The `mouse` setting: whether clicks go to the app.
    pub fn mouse_on(&self) -> bool {
        self.mouse
    }

    /// The `window_title` setting: whether the window's title shows the unread count
    /// ([`Self::take_window_title`]).
    pub fn window_title_on(&self) -> bool {
        self.window_title
    }

    /// Whether the session has ended (logged out or waiting on the login/reauth form).
    pub fn is_logged_out(&self) -> bool {
        self.logged_out
    }

    /// Whether an account with no rooms yet is still waiting for the worker's first server
    /// answer (`MatrixEvent::CaughtUp`). Also before it is known whether there is a login
    /// at all: at every start the worker first opens the saved one.
    pub(crate) fn initial_sync_pending(&self) -> bool {
        self.rooms.is_empty()
            && !self.is_logged_out()
            && (self.user_id.is_some() || self.matrix.is_some())
            && !self.caught_up
            && !self.connection_lost()
    }

    /// Whether the app knows that nothing reaches the server now. (Where a request only waits for
    /// its answer it does not.)
    pub(crate) fn connection_lost(&self) -> bool {
        matches!(
            self.sync,
            Some(SyncStatus::Offline | SyncStatus::Error(_) | SyncStatus::Stopped)
        )
    }

    /// Asks the Matrix worker to wake or restart sync when returning from background or
    /// regaining network connectivity.
    pub fn nudge_sync(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::NudgeSync);
        }
    }

    /// The browser has lost its network: the bar says so at once.
    pub fn network_gone(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::NetworkGone);
        }
    }

    /// Asks the Matrix worker to pause sync and the send queue before the browser freezes
    /// the tab (`A1-8`, `A1-9`).
    pub fn pause_sync(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::PauseSync);
        }
    }

    /// Asks the Matrix worker to resume sync and the send queue after the browser unfreezes
    /// the tab (`A1-8`, `A1-9`).
    pub fn resume_sync(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::ResumeSync);
            // While paused, the worker holds only so many commands and drops what the app
            // says of big uploads past them: it is said again in full, after the resume
            // and after what the worker held, so that what the store notes is what the app
            // has.
            self.renote_big_uploads();
        }
    }

    /// For tests: the configuration is the file at `file`, written to as the
    /// running app writes its own.
    #[cfg(test)]
    pub(crate) fn set_config_file(&mut self, file: &std::path::Path) {
        let files = self.storage.files().expect("the app's storage is files");
        *files = std::mem::take(files).with_config(file);
        self.config_stored = true;
    }

    /// For tests: the saved messages are kept in the file `file`.
    #[cfg(test)]
    pub(crate) fn set_saved_file(&mut self, file: &std::path::Path) {
        let files = self.storage.files().expect("the app's storage is files");
        *files = std::mem::take(files).with_saved(file);
        self.bookmarks.stored = true;
    }

    /// For tests outside `app`: a worker to talk to, as with an account.
    #[cfg(test)]
    pub(crate) fn connect_for_test(&mut self, matrix: MatrixHandle) {
        self.is_demo = false;
        self.matrix = Some(matrix);
    }

    /// For tests: what was asked to be opened since the last look.
    #[cfg(test)]
    pub(crate) fn take_opened(&mut self) -> Vec<String> {
        let (opened, rest) = std::mem::take(&mut self.os_requests)
            .into_iter()
            .partition::<Vec<_>, _>(|request| matches!(request, OsRequest::Open(_)));
        self.os_requests = rest;
        opened
            .into_iter()
            .filter_map(|request| match request {
                OsRequest::Open(target) => Some(target),
                OsRequest::RaiseWindow(_)
                | OsRequest::ClearNoticeIcons
                | OsRequest::ClearCrashNote
                | OsRequest::RequestNotificationPermission
                | OsRequest::PushSubscribe { .. }
                | OsRequest::PushUnsubscribe { .. }
                | OsRequest::Navigate(_)
                | OsRequest::Reload
                | OsRequest::PickFiles { .. }
                | OsRequest::Download { .. }
                | OsRequest::DownloadSecret { .. }
                | OsRequest::ReadClipboard { .. }
                | OsRequest::EstimateStorage { .. }
                | OsRequest::ApplyUpdate
                | OsRequest::DecodeImage { .. }
                | OsRequest::StoreAnimBlob { .. }
                | OsRequest::DownscaleAvatar { .. }
                | OsRequest::SampleBitmapRgba { .. }
                | OsRequest::ReleaseImages(_)
                | OsRequest::UnlockAudio { .. }
                | OsRequest::ReleaseAudio
                | OsRequest::PlayAudio { .. }
                | OsRequest::PlayVoicePreview { .. }
                | OsRequest::AudioControl { .. }
                | OsRequest::UnlockVideo
                | OsRequest::ReleaseVideo
                | OsRequest::PlayVideo { .. }
                | OsRequest::DownloadVideo { .. }
                | OsRequest::CloseVideo
                | OsRequest::StartRecording { .. }
                | OsRequest::RecordControl { .. } => None,
            })
            .collect()
    }

    pub(crate) fn show_toast(&mut self, text: impl Into<String>) {
        // Toasts often quote what a server or another person said.
        let text = crate::text::sanitize_line(&text.into());
        self.toast = Some((text, Instant::now()));
        self.toast_truncated = false;
        self.toast_room = None;
    }

    /// Called when something in the config or themes directory changed (or on
    /// request): follows a changed `theme` setting and loads the wanted theme again.
    /// Quiet unless a theme file is broken: a desktop recolouring itself should not
    /// pop up messages, and a theme that a generator has yet to write is just awaited.
    pub fn reload_theme(&mut self) {
        self.dirty = true;
        self.theme_names = Theme::available(self.storage.as_ref());
        let loaded = self
            .config_stored
            .then(|| Config::load_from(self.storage.as_ref()));
        // What the doctor says about the file follows it; the settings themselves
        // (but the theme) are read at start only.
        match &loaded {
            Some(Ok(config)) => {
                self.found.config_broken = false;
                self.found.ignored_settings = config.ignored.clone();
                let problems = Keymap::from_config(config).1.len();
                if problems != self.found.key_problems {
                    tracing::info!(problems, "key bindings in the config read again");
                    self.found.key_problems = problems;
                }
            }
            Some(Err(_)) => self.found.config_broken = true,
            None => {}
        }
        if let Some(Ok(config)) = loaded {
            let (cfg_dark, cfg_light) = config.paired_themes();
            if config.theme != self.config_theme
                || cfg_dark != self.config_theme_dark
                || cfg_light != self.config_theme_light
            {
                self.base_theme = config.theme.clone();
                self.theme_dark = cfg_dark.clone();
                self.theme_light = cfg_light.clone();
                self.config_theme = config.theme;
                self.config_theme_dark = cfg_dark;
                self.config_theme_light = cfg_light;
                self.wanted_theme = self.desired_theme();
            }
        }
        if self.has_theme_pair()
            && let Some(Modal::Settings(menu)) = &mut self.modal
        {
            menu.show_theme_pair = true;
        }
        let name = self.wanted_theme.clone();
        let exists =
            Theme::builtin(&name).is_some() || self.storage.exists(&Key::Theme(name.clone()));
        if exists {
            self.set_theme(&name);
        }
    }

    fn has_theme_pair(&self) -> bool {
        self.theme_dark.is_some() || self.theme_light.is_some()
    }

    fn desired_theme(&self) -> String {
        desired_theme_for(
            self.color_scheme,
            self.theme_dark.as_deref(),
            self.theme_light.as_deref(),
            &self.base_theme,
        )
    }

    /// Monotonic revision of the theme: increments whenever the active theme or the
    /// dark/light pair changes.
    pub fn theme_rev(&self) -> u64 {
        self.theme_rev
    }

    /// Palette colours of the active theme, for a browser shell's HTML chrome around the grid.
    pub fn page_colors(&self) -> crate::theme::PageColors {
        self.theme.page_colors()
    }

    /// [`Self::page_colors`] of the theme the app would start with in `scheme`: a browser
    /// shell keeps them for its page's next start, which is painted before the app runs.
    /// `None` when that theme cannot be read.
    pub fn page_colors_in(&self, scheme: ColorScheme) -> Option<crate::theme::PageColors> {
        let name = desired_theme_for(
            scheme,
            self.theme_dark.as_deref(),
            self.theme_light.as_deref(),
            &self.base_theme,
        );
        if name == self.wanted_theme {
            return Some(self.page_colors());
        }
        let mut theme = Theme::load(&name, self.storage.as_ref()).ok()?;
        only_shown_colors(&mut theme, self.truecolor, self.no_color);
        Some(theme.page_colors())
    }

    /// Switches to the theme paired with `scheme` if a dark/light pair is configured.
    pub fn on_color_scheme(&mut self, scheme: ColorScheme) {
        if self.color_scheme == scheme {
            return;
        }
        self.color_scheme = scheme;
        let next = self.desired_theme();
        if next != self.wanted_theme {
            self.set_theme(&next);
            self.dirty = true;
        }
    }

    fn set_theme(&mut self, name: &str) {
        self.wanted_theme = name.to_owned();
        match Theme::load(name, self.storage.as_ref()) {
            Ok(theme) => {
                self.theme = theme;
                self.adopt_theme(name);
            }
            Err(err) => self.theme_failed(name, &err),
        }
    }

    /// Takes the theme `name` just put in place as it was read: its problems told, its
    /// colours made fit for the terminal.
    fn adopt_theme(&mut self, name: &str) {
        for warning in &self.theme.warnings {
            tracing::warn!(theme = name, "{warning}");
        }
        let problems = self.theme.warnings.len();
        if problems > 0 {
            self.show_toast(format!("Theme {name}: {problems} problem(s), see the log"));
        }
        only_shown_colors(&mut self.theme, self.truecolor, self.no_color);
        self.theme_rev += 1;
    }

    /// The theme `name` could not be read: the one in use stays.
    fn theme_failed(&mut self, name: &str, err: &anyhow::Error) {
        tracing::warn!(theme = name, why = %crate::logsafe::kind_any(err), "could not load theme");
        self.show_toast(format!("Could not load theme {name}: {err:#}"));
    }

    /// Moves to the next or previous theme and remembers the choice.
    fn step_theme(&mut self, delta: isize) {
        // Look again: a generator may have written a new theme since.
        self.theme_names = Theme::available(self.storage.as_ref());
        let count = self.theme_names.len() as isize;
        let at = self
            .theme_names
            .iter()
            .position(|n| *n == self.wanted_theme)
            .map_or(0, |i| (i as isize + delta).rem_euclid(count) as usize);
        let name = self.theme_names[at].clone();
        self.apply_theme(name);
    }

    /// Cycles `theme_dark` or `theme_light` through `(unset)` and available themes.
    fn step_slot_theme(&mut self, slot: ColorScheme, delta: isize) {
        self.theme_names = Theme::available(self.storage.as_ref());
        let current = match slot {
            ColorScheme::Dark => self.theme_dark.as_deref(),
            ColorScheme::Light => self.theme_light.as_deref(),
        };
        let cur = match current {
            None => 0usize,
            Some(name) => self
                .theme_names
                .iter()
                .position(|n| n == name)
                .map_or(0, |i| i + 1),
        };
        let count = (self.theme_names.len() + 1) as isize;
        let at = (cur as isize + delta).rem_euclid(count) as usize;
        let next = if at == 0 {
            None
        } else {
            Some(self.theme_names[at - 1].clone())
        };
        let key = match slot {
            ColorScheme::Dark => {
                self.theme_dark = next.clone();
                self.config_theme_dark = next.clone();
                "theme_dark"
            }
            ColorScheme::Light => {
                self.theme_light = next.clone();
                self.config_theme_light = next.clone();
                "theme_light"
            }
        };
        match next {
            Some(name) => self.save_setting(key, name),
            None => self.remove_setting(key),
        }
        self.theme_pair_changed();
    }

    /// Follows a changed dark/light pair. The other scheme's theme may be all that changed,
    /// and what is kept for it ([`Self::page_colors_in`]) has to follow too: so
    /// [`Self::theme_rev`] moves in any case.
    fn theme_pair_changed(&mut self) {
        self.theme_rev += 1;
        let desired = self.desired_theme();
        if desired != self.wanted_theme {
            self.set_theme(&desired);
        }
    }

    fn toggle_theme_pairing(&mut self) {
        let on = self.has_theme_pair()
            || matches!(self.modal, Some(Modal::Settings(ref menu)) if menu.show_theme_pair);
        if on {
            self.theme_dark = None;
            self.theme_light = None;
            self.config_theme_dark = None;
            self.config_theme_light = None;
            self.remove_setting("theme_dark");
            self.remove_setting("theme_light");
            self.theme_pair_changed();
            if let Some(Modal::Settings(menu)) = &mut self.modal {
                menu.show_theme_pair = false;
            }
        } else if let Some(Modal::Settings(menu)) = &mut self.modal {
            menu.show_theme_pair = true;
        }
    }

    /// Loads `name`, remembers it, and saves it to the configuration (to the active
    /// dark/light slot when paired, otherwise to `theme`).
    fn apply_theme(&mut self, name: String) {
        self.set_theme(&name);
        if self.has_theme_pair() {
            match self.color_scheme {
                ColorScheme::Dark => {
                    self.theme_dark = Some(name.clone());
                    self.config_theme_dark = Some(name.clone());
                    self.save_setting("theme_dark", name);
                }
                ColorScheme::Light => {
                    self.theme_light = Some(name.clone());
                    self.config_theme_light = Some(name.clone());
                    self.save_setting("theme_light", name);
                }
            }
        } else {
            self.base_theme = name.clone();
            self.config_theme = name.clone();
            // `rat-dark` chosen in light mode stays: without `theme_light` it would turn
            // into its light partner at the next start or switch.
            if self.color_scheme == ColorScheme::Light && name == DEFAULT_THEME {
                self.theme_light = Some(name.clone());
                self.config_theme_light = Some(name.clone());
                self.save_setting("theme_light", name.clone());
            }
            self.save_setting("theme", name);
        }
    }

    /// Writes one setting to the configuration file (there is none in demo mode).
    fn save_setting(&mut self, key: &str, value: impl Into<toml_edit::Value>) {
        if !self.config_stored {
            return;
        }
        if let Err(err) = crate::config::save_setting(self.storage.as_ref(), key, value) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), key, "could not save setting");
            self.show_toast(format!("Could not save the setting: {err:#}"));
        }
    }

    /// Removes one setting from the configuration file (there is none in demo mode).
    fn remove_setting(&mut self, key: &str) {
        if !self.config_stored {
            return;
        }
        if let Err(err) = crate::config::remove_setting(self.storage.as_ref(), key) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), key, "could not remove setting");
            self.show_toast(format!("Could not save the setting: {err:#}"));
        }
    }

    /// Quick-reaction slots resolved with the current [`Self::skin_tone`] applied live.
    pub(crate) fn quick_reactions(&self) -> Vec<&'static emojis::Emoji> {
        crate::emoji::resolve_quick_reactions(
            self.quick_reactions_config.as_deref(),
            self.skin_tone,
        )
    }

    /// What the settings menu shows next to a row.
    pub(crate) fn setting_value(&self, setting: Setting) -> String {
        let switch = |on: bool| if on { "on" } else { "off" }.to_owned();
        match setting {
            Setting::Theme => self.wanted_theme.clone(),
            Setting::ThemePairing => switch(
                self.has_theme_pair()
                    || matches!(self.modal, Some(Modal::Settings(ref menu)) if menu.show_theme_pair),
            ),
            Setting::ThemeDark => self.theme_dark.as_deref().unwrap_or("(unset)").to_owned(),
            Setting::ThemeLight => self.theme_light.as_deref().unwrap_or("(unset)").to_owned(),
            Setting::SidebarWidth => self.sidebar.width.to_string(),
            Setting::TextSize => format!("{} px", self.text_size),
            Setting::RoomPreviews => switch(self.room_previews),
            Setting::LinkPreviews => self.link_previews.label().to_owned(),
            Setting::DateStyle => self.date_style.label().to_owned(),
            Setting::SkinTone => self.skin_tone.label().to_owned(),
            Setting::BigEmoji => switch(self.big_emoji),
            Setting::AnimatedImages => self.animated_images.label().to_owned(),
            Setting::PhoneEnter => self.phone_enter.label().to_owned(),
            Setting::Mouse => switch(self.mouse),
            Setting::EscClosesChat => switch(self.esc_closes_chat),
            Setting::RoomsBar => switch(self.rooms_bar),
            Setting::TypingNotices => switch(self.typing_notices),
            Setting::ReadReceipts => switch(self.read_receipts),
            Setting::ReadMarkers => switch(self.read_markers),
            Setting::RemovePictureMetadata => switch(self.remove_picture_metadata),
            Setting::SearchHistory => if self.search_history {
                "3 months"
            } else {
                "off"
            }
            .to_owned(),
            Setting::Notifications => crate::notify::setting_label(
                self.platform,
                self.notify_mode != crate::notify::NotifyMode::Off,
                self.notification_permission,
            )
            .to_owned(),
            Setting::DoNotDisturb => switch(self.do_not_disturb),
            Setting::WindowTitle => switch(self.window_title),
            Setting::DownloadDir => crate::files::display(&self.download_dir()),
            Setting::AudioPlayer => self.audio.setting_text(),
            Setting::PlaybackSpeed => match self.audio_speed_refused() {
                Some(why) => format!("{} ({why})", self.audio.speed.label()),
                None => self.audio.speed.label().to_owned(),
            },
            Setting::AudioRecorder => self.audio.recorder_setting_text(),
            Setting::TranscribeCommand => self.notes.transcribe_text(),
            Setting::TranscribeModel => match self.notes.transcribe_model.trim() {
                "" => "(not set)".to_owned(),
                model => crate::text::sanitize_line(model),
            },
            Setting::TranslateCommand => self.notes.translate_text(),
            Setting::TranslateLanguage => crate::notes::language(&self.notes.translate_language),
            Setting::KeepNotes => switch(self.notes.keep),
            Setting::SummaryCommand => self.summary_setting_text(),
            Setting::Keys => self.keymap.preset_summary(),
            Setting::Connection => self.connection_text(),
            Setting::Profile => self.own_profile_summary(),
            Setting::Encryption => crate::verify::setting_text(self.verify.security).to_owned(),
            Setting::Sessions | Setting::Keywords | Setting::Doctor => "Enter to view".to_owned(),
            Setting::KeyBackup => {
                crate::devices::backup_setting_text(self.verify.security).to_owned()
            }
            Setting::IgnoredUsers => match self.ignored_users.len() {
                0 => "None".to_owned(),
                1 => "1 user".to_owned(),
                n => format!("{n} users"),
            },
            Setting::RecordVoice => {
                if !self.browser_voice_supported() {
                    "not available".to_owned()
                } else if self.record_voice {
                    "on".to_owned()
                } else {
                    "off".to_owned()
                }
            }
            Setting::PushWhenClosed => self.push_shown().value.to_owned(),
            Setting::Logout => self.user_id.clone().unwrap_or_default(),
        }
    }

    /// Changes a setting from the menu: `delta` is -1 or 1 for ◂ ▸, 0 for Enter or a
    /// click on the row.
    fn change_setting(&mut self, setting: Setting, delta: i8) {
        if !setting.available_on(self.platform) {
            return;
        }
        // ◂ ▸ are for a value: a field and a window open with Enter.
        if delta != 0 && !matches!(setting.kind(), SettingKind::Switch | SettingKind::Choice) {
            return;
        }
        match setting {
            Setting::Theme => self.step_theme(if delta < 0 { -1 } else { 1 }),
            Setting::ThemePairing => self.toggle_theme_pairing(),
            Setting::ThemeDark => {
                self.step_slot_theme(ColorScheme::Dark, if delta < 0 { -1 } else { 1 });
            }
            Setting::ThemeLight => {
                self.step_slot_theme(ColorScheme::Light, if delta < 0 { -1 } else { 1 });
            }
            Setting::SidebarWidth => {
                if delta != 0 {
                    let width = self.sidebar.width.saturating_add_signed(2 * delta as i16);
                    self.sidebar.width = width.clamp(SIDEBAR_MIN, max_sidebar(self.screen.width));
                    self.save_setting("sidebar_width", self.sidebar.width as i64);
                }
            }
            Setting::TextSize => {
                if delta != 0 {
                    self.step_text_size(if delta < 0 { -1 } else { 1 });
                }
            }
            Setting::Mouse => {
                self.mouse = !self.mouse;
                if !self.mouse {
                    // No more pointer events will come to clear this.
                    self.dragging_splitter = false;
                }
                self.save_setting("mouse", self.mouse);
            }
            Setting::EscClosesChat => {
                self.esc_closes_chat = !self.esc_closes_chat;
                self.save_setting("esc_closes_chat", self.esc_closes_chat);
                // Switched off, there is no such thing as no chat open: the room
                // that was left is back (with no rooms at all, the first one that
                // comes opens as at the start).
                if !self.esc_closes_chat && self.chat_closed {
                    if self.active < self.rooms.len() {
                        // `show_room`: the list follows, out of a space the room is
                        // not in.
                        self.show_room(self.active);
                    } else {
                        self.chat_closed = false;
                    }
                }
            }
            Setting::RoomsBar => {
                self.rooms_bar = !self.rooms_bar;
                self.save_setting("rooms_bar", self.rooms_bar);
                // Pictures are placed by row: the chat moves up or down a line.
                self.repaint = true;
            }
            Setting::TypingNotices => {
                self.typing_notices = !self.typing_notices;
                self.save_setting("typing_notices", self.typing_notices);
                self.update_typing();
            }
            Setting::ReadReceipts => {
                self.read_receipts = !self.read_receipts;
                self.save_setting("read_receipts", self.read_receipts);
            }
            Setting::DoNotDisturb => {
                self.do_not_disturb = !self.do_not_disturb;
                self.save_setting("do_not_disturb", self.do_not_disturb);
                // What was waiting to be shown is not shown later either.
                self.pending_notices.clear();
                self.count_notices.clear();
                self.show_toast(if self.do_not_disturb {
                    "Do not disturb: no notifications"
                } else {
                    "Notifications are back on"
                });
            }
            Setting::WindowTitle => {
                self.window_title = !self.window_title;
                self.save_setting("window_title", self.window_title);
                // Off, the event loop puts the old title back; on again, ours is
                // written at once.
                self.title_written = None;
            }
            Setting::ReadMarkers => {
                self.read_markers = !self.read_markers;
                self.save_setting("read_markers", self.read_markers);
                // The rows are laid out afresh.
                self.timeline_rev += 1;
            }
            Setting::RemovePictureMetadata => {
                // Every command that sends a picture says it (`App::picture_metadata`).
                self.remove_picture_metadata = !self.remove_picture_metadata;
                self.save_setting("remove_picture_metadata", self.remove_picture_metadata);
            }
            Setting::SearchHistory => {
                self.search_history = !self.search_history;
                self.save_setting("search_history", self.search_history);
                // Off stops a fetch at once; on starts one unless one finished.
                self.send_matrix(MatrixCmd::SearchHistory {
                    enabled: self.search_history,
                });
            }
            Setting::PhoneEnter => {
                self.phone_enter = self.phone_enter.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("phone_enter", self.phone_enter.name());
            }
            Setting::PlaybackSpeed => {
                self.step_audio_speed(if delta < 0 { -1 } else { 1 });
            }
            Setting::LinkPreviews => {
                self.link_previews = self.link_previews.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("link_previews", self.link_previews.name());
                // The rows are laid out afresh (the previews appear or go).
                self.timeline_rev += 1;
            }
            Setting::DateStyle => {
                self.date_style = self.date_style.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("date_style", self.date_style.name());
                // Nothing else to do: the style is part of what the rows are laid out
                // with (`App::dates`), so they are laid out afresh with it.
            }
            Setting::SkinTone => {
                self.skin_tone = self.skin_tone.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("skin_tone", self.skin_tone.name());
            }
            Setting::BigEmoji => {
                self.big_emoji = !self.big_emoji;
                // The rows are laid out with it (see `Lay::big`), so they follow by
                // themselves.
                self.save_setting("big_emoji", self.big_emoji);
            }
            Setting::AnimatedImages => {
                self.animated_images = self.animated_images.step(if delta < 0 { -1 } else { 1 });
                self.images.set_animated_images(self.animated_images);
                self.save_setting("animated_images", self.animated_images.name());
            }
            Setting::RoomPreviews => {
                self.room_previews = !self.room_previews;
                self.send_matrix(MatrixCmd::Previews(self.room_previews));
                self.sidebar.reveal_cursor = true;
                self.save_setting("room_previews", self.room_previews);
            }
            Setting::Notifications => {
                use crate::notify::{NotificationPermission, NotifyMode};
                if self.platform.is_browser() {
                    if self.notification_permission == NotificationPermission::Unavailable {
                        self.show_toast("Notifications are not available in this browser");
                        return;
                    }
                    let granted = self.notification_permission == NotificationPermission::Granted;
                    let on_mode = match self.notify_mode_on {
                        NotifyMode::Desktop => NotifyMode::Desktop,
                        NotifyMode::Auto | NotifyMode::Terminal | NotifyMode::Off => {
                            NotifyMode::Auto
                        }
                    };
                    if delta > 0 {
                        // "Allow notifications": keep notifications on and ask the
                        // browser for permission inside the user's gesture.
                        if self.notify_mode == NotifyMode::Off {
                            self.notify_mode = on_mode;
                            self.save_setting("notifications", self.notify_mode.name());
                        }
                        if !granted {
                            self.os_requests
                                .push(OsRequest::RequestNotificationPermission);
                        }
                    } else {
                        self.notify_mode = if self.notify_mode == NotifyMode::Off {
                            on_mode
                        } else {
                            NotifyMode::Off
                        };
                        self.save_setting("notifications", self.notify_mode.name());
                        if self.notify_mode != NotifyMode::Off && !granted {
                            self.os_requests
                                .push(OsRequest::RequestNotificationPermission);
                        }
                    }
                } else {
                    self.notify_mode = if self.notify_mode == NotifyMode::Off {
                        self.notify_mode_on
                    } else {
                        NotifyMode::Off
                    };
                    self.save_setting("notifications", self.notify_mode.name());
                }
            }
            Setting::PushWhenClosed => self.change_push(delta),
            Setting::RecordVoice => {
                if !self.browser_voice_supported() {
                    self.record_voice = false;
                    self.show_toast(
                        "This browser cannot record voice messages (needs MediaRecorder with WebM/Opus)",
                    );
                    return;
                }
                self.record_voice = !self.record_voice;
                self.save_setting("record_voice", self.record_voice);
                if self.record_voice {
                    self.show_toast(
                        "Voice message recording enabled; the microphone is asked when you first record",
                    );
                } else {
                    self.cancel_recording();
                    self.stop_draft_audio();
                    self.show_toast("Record voice messages: off");
                }
            }
            Setting::DownloadDir
            | Setting::AudioPlayer
            | Setting::AudioRecorder
            | Setting::TranscribeCommand
            | Setting::TranscribeModel
            | Setting::TranslateCommand
            | Setting::TranslateLanguage
            | Setting::SummaryCommand => {
                if let SettingKind::Text(typed) = setting.kind() {
                    let text = self.setting_text(typed);
                    if let Some(Modal::Settings(menu)) = &mut self.modal {
                        menu.editing = Some(LineEdit::from(text.as_str()));
                    }
                }
            }
            Setting::KeepNotes => self.toggle_keep_notes(),
            Setting::Keys => self.open_keybinds_editor(),
            Setting::Connection => {}
            Setting::Doctor => {
                // In the settings' place; any other popup stays.
                if matches!(self.modal, Some(Modal::Settings(_))) {
                    self.modal = None;
                }
                self.open_doctor();
            }
            Setting::Profile => {
                self.modal = None;
                self.open_own_profile();
            }
            Setting::Encryption => {
                self.modal = None;
                self.start_verification();
            }
            Setting::IgnoredUsers => self.open_ignored_users(),
            Setting::Sessions => self.open_sessions(),
            Setting::Keywords => self.open_keywords(),
            Setting::KeyBackup => self.open_keys(),
            Setting::Logout => {
                if self.is_demo() {
                    self.show_toast("The demo has no account to log out of");
                    return;
                }
                if !self.worker_live() {
                    self.show_toast("Not connected; restart the connection before logging out");
                    return;
                }
                match self.pressed(About::Logout) {
                    Pressed::Yes => {
                        self.modal = None;
                        self.send_matrix(MatrixCmd::Logout);
                        // Nothing may be sent for the old session from here on.
                        self.reset_session();
                        // At once: a quit before the worker is done must not leave them.
                        self.forget_what_the_account_kept();
                        self.show_toast("Logging out…");
                    }
                    Pressed::Asks => {
                        // The question does not wait for the answer.
                        let request = self.devices.next_request + 1;
                        self.devices.next_request = request;
                        if let Some(Modal::Settings(menu)) = &mut self.modal {
                            menu.logout_asks(request);
                        }
                        self.send_matrix(MatrixCmd::Devices(
                            crate::matrix::DevicesCmd::CatchesAfterLogout { request },
                        ));
                        self.ask_queued();
                    }
                    Pressed::Waits => {}
                }
            }
        }
    }

    /// Whether messages may be caught after a logout: not where it is known that they are not.
    pub(crate) fn may_catch(&self) -> bool {
        use crate::matrix::Catching;
        !matches!(
            self.devices.catching,
            Some(Catching::Off | Catching::Unsupported)
        )
    }

    /// What the "Log out" of the login screen (of a session to log in to again) asks: what
    /// that always loses, and what else ([`App::losses_at_login`]).
    pub(crate) fn logout_offer(&self) -> String {
        let offer = LoginForm::LOGOUT_OFFER;
        match self.losses_at_login() {
            Some(losses) => format!("{offer} {losses}"),
            None => offer.to_owned(),
        }
    }

    /// The same in few words, for where these have no room.
    pub(crate) fn logout_offer_in_short(&self) -> String {
        let mut offer = LoginForm::LOGOUT_OFFER_SHORT.to_owned();
        for lost in [self.unsent_in_short(), self.old_stores_lost()]
            .into_iter()
            .flatten()
        {
            offer.push_str(", ");
            offer.push_str(&lost);
        }
        offer
    }

    /// What a logout at the login screen loses beside what it always says there: what
    /// still waits to be sent, drafts, and the stores of earlier logins.
    pub(crate) fn losses_at_login(&self) -> Option<String> {
        let unsent = self.unsent_words();
        let unsent = unsent.map(|(some, them)| format!("{some}: logging out drops {them}."));
        let lost = [unsent, self.earlier_stores_lost()];
        let lost: Vec<String> = lost.into_iter().flatten().collect();
        (!lost.is_empty()).then(|| lost.join(" "))
    }

    /// The stores that go with a logout, in few words.
    fn old_stores_lost(&self) -> Option<String> {
        match self.earlier_stores {
            0 => None,
            1 => Some("1 old store".to_owned()),
            count => Some(format!("{count} old stores")),
        }
    }

    /// What a logout also deletes: the stores set aside at earlier logins of the
    /// account ([`MatrixEvent::EarlierStores`]), if any.
    pub(crate) fn earlier_stores_lost(&self) -> Option<String> {
        match self.earlier_stores {
            0 => None,
            1 => Some(LOGOUT_EARLIER_STORE.to_owned()),
            count => Some(format!(
                "Logging out also deletes the {count} stores kept here from earlier logins \
                 of this account, with their keys."
            )),
        }
    }

    /// What a logout loses that the user may not know of, for its confirmation:
    /// messages not sent yet (or a change to one, or a file on its way), drafts, where key
    /// backup is known not to be on, the keys of what can be read here, and the stores
    /// set aside at earlier logins of the account. None when it loses only what the
    /// setting's hint says.
    pub(crate) fn logout_losses(&self) -> Option<String> {
        let lost = match (self.unsent_words(), self.loses_keys()) {
            (None, false) => None,
            (Some((some, them)), false) => Some(format!("{some}: logging out drops {them}.")),
            (None, true) => Some(LOGOUT_NO_BACKUP.to_owned()),
            (Some((some, them)), true) => Some(format!(
                "{some}, and key backup is not on: logging out drops {them}, and encrypted \
                 messages read here may not open again."
            )),
        };
        match (lost, self.earlier_stores_lost()) {
            (None, None) => None,
            (Some(lost), None) => Some(lost),
            (None, Some(earlier)) => Some(earlier),
            (Some(lost), Some(earlier)) => Some(format!("{lost} {earlier}")),
        }
    }

    /// The same losses as [`App::logout_losses`] names, in few words, for where its
    /// sentences have no room.
    pub(crate) fn logout_losses_in_short(&self) -> Option<String> {
        let lost = [
            self.unsent_in_short(),
            self.loses_keys().then(|| "keys (no backup)".to_owned()),
            self.old_stores_lost(),
        ];
        let lost: Vec<String> = lost.into_iter().flatten().collect();
        (!lost.is_empty()).then(|| format!("Lost: {}", lost.join(", ")))
    }

    /// Whether a logout loses the keys, since key backup is known not to be on.
    fn loses_keys(&self) -> bool {
        self.verify.security.is_some_and(|security| {
            !matches!(
                security.backup,
                crate::matrix::BackupStatus::Enabled | crate::matrix::BackupStatus::Downloading
            )
        })
    }

    /// The user logs out: what the account kept in the storage goes, with everything
    /// set aside or half written for it. The saved messages name its rooms and
    /// messages; the kept notes are message text in plain form. Done the moment the
    /// user confirms (the app may be closed before the worker has removed the
    /// session) and again once the worker says it has (`MatrixEvent::LoggedOut`), for
    /// anything written in between. Best effort; a failure is logged by its kind.
    /// (A session that merely ended keeps the saved messages: see `NeedLogin`.)
    fn forget_what_the_account_kept(&mut self) {
        if self.bookmarks.stored
            && let Err(err) = self
                .storage
                .remove(&Key::Saved, crate::storage::Removal::All)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove the saved messages");
        }
        if self.bookmarks.stored
            && let Err(err) = self
                .storage
                .remove(&Key::RecentEmoji, crate::storage::Removal::All)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove recent emoji");
        }
        self.recent_emoji = Default::default();
        self.offline_drafts.clear();
        self.reopen_room = None;
        self.explicit_logout = true;
        #[cfg(not(target_family = "wasm"))]
        {
            self.pending_drafts_load_user = None;
            self.pending_drafts_remove_requested = true;
        }
        self.remove_all_notes();
        self.pending_pastes.clear();
        // This device's subscription goes with the account (the worker removes its
        // pusher before it logs out).
        self.forget_push();
    }

    /// A message that deserves a notification arrived. It is shown unless the user is
    /// looking right at it: the window has the focus and that room is open.
    fn on_notice(&mut self, notice: crate::matrix::Notice) {
        // Watching means the message is on screen right now: this room and this
        // thread (or the room itself), at the newest message, nothing covering it.
        let watching = self.window_focused
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && self.timeline.scroll == 0
            && !self.timeline.detached
            && self.room().is_some_and(|room| room.id == notice.room_id)
            && self.threads.open_root() == notice.thread.as_deref();
        if self.notify_mode == crate::notify::NotifyMode::Off
            || !self.notifications_allowed()
            || self.do_not_disturb
            || watching
            || self.logged_out
        {
            return;
        }
        // A burst (a busy room, catching up after sleep) must not flood the desktop:
        // one notification per room every few seconds, and a few per half minute in all.
        let now = Instant::now();
        self.shown_notices
            .retain(|(at, _)| now.duration_since(*at) < NOTICE_WINDOW);
        let same_room = self.shown_notices.iter().any(|(at, room)| {
            room.as_deref() == Some(notice.room_id.as_str())
                && now.duration_since(*at) < NOTICE_PER_ROOM
        });
        if same_room || self.shown_notices.len() >= NOTICE_MOST {
            return;
        }
        self.shown_notices.push((now, Some(notice.room_id.clone())));
        self.pending_notices.push(notice);
    }

    /// A notification with sender and text: it is shown in place of one of the count that
    /// waits for the same room.
    fn on_detailed_notice(&mut self, notice: crate::matrix::Notice) {
        self.detailed_notices
            .insert(notice.room_id.clone(), Instant::now());
        self.count_notices
            .retain(|(_, waiting)| waiting.room_id != notice.room_id);
        self.on_notice(notice);
    }

    /// One that comes some time after its message. If the count of its room was told
    /// meanwhile, the message was: not again. If one of the count still waits, that is this
    /// message or a newer one.
    fn on_late_notice(&mut self, notice: crate::matrix::Notice) {
        let waits = self
            .count_notices
            .iter()
            .any(|(_, waiting)| waiting.room_id == notice.room_id);
        let told = self
            .counted_notices
            .get(&notice.room_id)
            .is_some_and(|at| at.elapsed() < COUNTED_COVERS);
        if waits || !told {
            self.on_detailed_notice(notice);
        }
    }

    /// The user clicked the desktop notification of a room: that room is opened, as
    /// if picked in the room list. Not while a question is open that has to be
    /// answered first (logging in, the recovery key, a device verification), and not
    /// for a room that is gone; what was merely being looked at (a menu, the command
    /// palette, the settings, a picture) makes way.
    ///
    /// A reminder's notification carries its message (`event`): that is where to go,
    /// if it is saved still. The notification that stood for several reminders
    /// names no room, and opens the list of saved messages.
    fn on_notice_click(&mut self, room_id: &str, event: Option<(String, Option<String>)>) {
        if self.logged_out
            || self.recovery_key_shown()
            || self.grant_running()
            || matches!(
                self.modal,
                Some(Modal::Login(_) | Modal::Recovery(_) | Modal::Verify(_))
            )
        {
            return;
        }
        let several_reminders = room_id.is_empty();
        let index = (!several_reminders)
            .then(|| self.rooms.iter().position(|room| room.id == room_id))
            .flatten();
        if index.is_none() && !several_reminders {
            return;
        }
        // The click was on the desktop, maybe with another window in front: ask for
        // ours to be shown.
        if let Some(command) = &self.notification_click_command {
            self.os_requests
                .push(OsRequest::RaiseWindow(command.clone()));
        }
        // (Nor is it opened over a message that was begun: that is said instead.)
        if self.message_written() {
            self.show_toast(begun::CHAT_BEGUN);
            return;
        }
        // A jump to a message that is still on its way would take the view
        // somewhere else afterwards.
        self.cancel_pending_jump();
        // Also if it is the room the app opened by itself: it is wanted now.
        self.keep_first_room();
        match self.modal {
            Some(Modal::Search(_)) => self.close_search(),
            Some(Modal::GlobalSearch(_)) => self.close_global_search(),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => self.close_manage(),
            Some(Modal::Gallery(_)) => self.close_gallery(),
            _ => self.modal = None,
        }
        self.help_open = false;
        self.images.close_viewer();
        // The jump goes to the room: the gallery does not come back, and its walk ends.
        // A video makes way too, the gallery's or one of the timeline's (playing over
        // the room the notification is about, or over the saved messages it opens).
        self.gallery_behind = None;
        self.timeline_viewer = None;
        self.end_lost_gallery_walk();
        self.drop_video();
        if let Some((event_id, _)) = &event
            && self.reminder_clicked(room_id, event_id)
        {
            return;
        }
        let Some(index) = index else {
            self.open_saved_list();
            return;
        };
        // Already there: nothing moves, a thread stays open, the place in the
        // messages is kept. Only a view of some older part of the room (after a
        // jump to a message) goes back to the newest messages, where the news is.
        if Some(index) == self.open_index() {
            if self.timeline.detached {
                self.return_to_live();
            }
            if let Some(open_id) = self.open_room_at_main_bottom().map(str::to_owned) {
                self.clear_room_notice_cooldown(&open_id);
            }
            return;
        }
        // The room list shows where we went, also when a space hid that room.
        if self.space.is_some() && !self.space_rooms.contains(room_id) {
            self.select_space(None);
        }
        self.open_room(index);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    /// Shows the count-based notifications that have waited long enough, unless a
    /// detailed one covered the room in the meantime.
    fn release_count_notices(&mut self, wait: Duration) {
        if self.count_notices.is_empty() {
            return;
        }
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.count_notices)
            .into_iter()
            .partition(|(since, _)| since.elapsed() >= wait);
        self.count_notices = waiting;
        self.detailed_notices
            .retain(|_, at| at.elapsed() < DETAILED_COVERS);
        self.counted_notices
            .retain(|_, at| at.elapsed() < COUNTED_COVERS);
        for (_, notice) in due {
            let covered = self
                .detailed_notices
                .get(&notice.room_id)
                .is_some_and(|at| at.elapsed() < DETAILED_COVERS);
            if !covered {
                self.counted_notices
                    .insert(notice.room_id.clone(), Instant::now());
                self.on_notice(notice);
            }
        }
    }

    /// Hands the waiting notifications to the event loop (test helper).
    #[cfg(test)]
    pub(crate) fn take_notices(
        &mut self,
    ) -> (Vec<crate::matrix::Notice>, crate::notify::NotifyMode, bool) {
        (
            std::mem::take(&mut self.pending_notices),
            self.notify_mode,
            self.notification_preview,
        )
    }

    fn resolve_notice_icon(&mut self, notice: &crate::matrix::Notice) -> crate::notify::NotifyIcon {
        let mode = match self.notify_mode {
            crate::notify::NotifyMode::Auto => self.notify_auto,
            mode @ (crate::notify::NotifyMode::Desktop
            | crate::notify::NotifyMode::Terminal
            | crate::notify::NotifyMode::Off) => mode,
        };
        if !self.notification_preview || mode != crate::notify::NotifyMode::Desktop {
            return crate::notify::NotifyIcon::Generic;
        }
        let room = self.rooms.iter().find(|r| r.id == notice.room_id);
        // Never download media for unaccepted invitations or pending knocks.
        let is_pending = room.is_some_and(|r| r.is_pending());
        let avatar = if is_pending {
            None
        } else {
            room.and_then(|r| r.avatar.clone())
        };
        if let Some(url) = avatar
            && let Some(pixels) = self.images.request_avatar(&url)
        {
            return crate::notify::NotifyIcon::Picture { key: url, pixels };
        }
        let tile_name = room
            .map(|r| r.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&notice.room);
        crate::notify::tile_icon(&self.theme, tile_name)
    }

    /// Notifications ready for delivery together with their resolved desktop icons (the
    /// shell writes the icon files).
    pub fn take_notices_with_icons(&mut self) -> ReadyNotices {
        let waiting = std::mem::take(&mut self.pending_notices);
        if !self.notifications_allowed() {
            // The browser has not allowed them: nothing waits for later.
            self.bookmarks.notices.clear();
            return ReadyNotices {
                items: Vec::new(),
                mode: self.notify_mode,
                preview: self.notification_preview,
                reminders: Vec::new(),
            };
        }
        let mut items = Vec::with_capacity(waiting.len());
        for notice in waiting {
            let icon = self.resolve_notice_icon(&notice);
            items.push((notice, icon));
        }
        let due = std::mem::take(&mut self.bookmarks.notices);
        let mut reminders = Vec::with_capacity(due.len());
        for reminder in due {
            // The one that stands for several is of no room.
            let icon = if reminder.count > 1 {
                crate::notify::NotifyIcon::Generic
            } else {
                self.resolve_notice_icon(&reminder.notice)
            };
            reminders.push((reminder, icon));
        }
        self.send_avatar_requests();
        ReadyNotices {
            items,
            mode: self.notify_mode,
            preview: self.notification_preview,
            reminders,
        }
    }

    /// True only when running in `--demo` mode (set once at construction; never flips on
    /// a live worker crash or session restart). Legacy tests that attach a mock handle
    /// directly onto `App::demo()` (`app.matrix = Some(_)`) are treated as live while the
    /// handle is present.
    pub(crate) fn is_demo(&self) -> bool {
        self.is_demo && self.matrix.is_none()
    }

    /// True when a live Matrix worker is attached, running, and not in the 5 s session
    /// error retry backoff.
    pub(crate) fn worker_live(&self) -> bool {
        !self.is_demo()
            && self.matrix.is_some()
            && self.worker_state == WorkerState::Running
            && !self.session_restarting
    }

    /// Truthful message for modal/action refusals when no live worker can take a request:
    /// demo text in `--demo`, reconnection text in live mode.
    pub(super) fn offline_or_demo_reason(&self) -> &'static str {
        if self.is_demo() {
            rooms::NO_ACCOUNT
        } else {
            "Not connected; try again once reconnected."
        }
    }

    pub(crate) fn worker_restarting(&self) -> bool {
        self.worker_state == WorkerState::Restarting || self.session_restarting
    }

    pub(crate) fn worker_stopped(&self) -> bool {
        self.worker_state == WorkerState::Stopped
    }

    pub(crate) fn worker_can_restart(&self) -> bool {
        self.worker_state == WorkerState::Stopped
            && self.matrix.is_none()
            && !self.platform.is_browser()
    }

    /// Called by the terminal shell when the background Matrix worker dies unexpectedly
    /// (`MatrixEvent::WorkerCrashed` or unexpected event-channel EOF). Drops the dead
    /// handle, clears every in-flight guard/spinner, preserves drafts/composer/rooms/active
    /// room, and surfaces either restarting or persistent fail-visible stopped state.
    pub fn on_worker_crashed(&mut self, auto_restarting: bool) {
        self.by_itself(Self::hear_all_late_drafts);
        self.matrix = None;
        self.session_restarting = false;
        if !auto_restarting {
            // Clear any earlier stale transient toast before rescuing in-flight work so
            // the persistent red `✕ connection stopped  [ Restart ]` pill shows right
            // away when nothing needed rescuing, while any file/message rescue notice
            // produced below still reaches the user.
            self.toast = None;
            self.toast_truncated = false;
            self.toast_room = None;
        }
        self.stash_sent_drafts_for_restart();
        let rescue = self.by_itself(Self::clear_in_flight_for_restart);
        self.worker_crashing = false;
        let unsure = self.take_crash_unsure();
        self.worker_restarted = true;
        self.worker_restart_requested = false;
        if auto_restarting {
            self.worker_state = WorkerState::Restarting;
            self.sync = Some(SyncStatus::Connecting);
            let msg = match (rescue.returned_files, rescue.restored_text) {
                (true, true) => {
                    "Connection stopped unexpectedly; restarting (attached files and unsent message kept)"
                }
                (true, false) => {
                    "Connection stopped unexpectedly; restarting (attached files returned)"
                }
                (false, true) => {
                    "Connection stopped unexpectedly; restarting (unsent message kept)"
                }
                (false, false) => "Connection stopped unexpectedly; restarting…",
            };
            if let Some(look) = unsure {
                self.show_toast(format!(
                    "Connection stopped unexpectedly; restarting. {look}"
                ));
            } else {
                self.show_toast(msg);
            }
        } else {
            self.worker_state = WorkerState::Stopped;
            self.sync = Some(SyncStatus::Stopped);
            match (rescue.returned_files, rescue.restored_text) {
                _ if let Some(look) = &unsure => {
                    self.show_toast(format!("Connection stopped. {look}"));
                }
                (true, true) => {
                    self.show_toast("Connection stopped; attached files and unsent message kept");
                }
                (true, false) => {
                    self.show_toast(
                        "Connection stopped; attached files were returned to the composer",
                    );
                }
                (false, true) => {
                    self.show_toast("Connection stopped; your unsent message was kept");
                }
                (false, false) => {}
            }
        }
        self.dirty = true;
    }

    /// Transitions the live app directly to `Stopped` with an explicit manual-restart
    /// notice (used when the previous `Client` did not drop within the respawn fence).
    pub fn on_worker_stopped_with(&mut self, toast: &str) {
        self.matrix = None;
        self.session_restarting = false;
        self.stash_sent_drafts_for_restart();
        let _ = self.by_itself(Self::clear_in_flight_for_restart);
        self.worker_crashing = false;
        let unsure = self.take_crash_unsure();
        self.worker_restarted = true;
        self.worker_restart_requested = false;
        self.worker_state = WorkerState::Stopped;
        self.sync = Some(SyncStatus::Stopped);
        if let Some(look) = unsure {
            self.show_toast(format!("{toast} {look}"));
        } else {
            self.show_toast(toast);
        }
        self.dirty = true;
    }

    /// Attaches a newly spawned background Matrix worker after a crash or manual restart.
    /// Keeps `worker_state = WorkerState::Restarting` until `MatrixEvent::LoggedIn` arrives
    /// so commands are held/refused cleanly during worker startup and never duplicated.
    /// Does not disturb demo mode (`--demo` never calls this).
    pub fn attach_worker(&mut self, handle: MatrixHandle) {
        self.is_demo = false;
        self.matrix = Some(handle);
        self.session_restarting = false;
        self.worker_crashing = false;
        self.crash_unsure.clear();
        self.worker_state = WorkerState::Restarting;
        self.worker_restart_requested = false;
        self.sync = Some(SyncStatus::Connecting);
        self.dirty = true;
    }

    /// Requests an immediate manual worker restart (resets the shell's restart budget).
    pub(crate) fn request_worker_restart(&mut self) {
        if !self.worker_can_restart() {
            return;
        }
        self.worker_restart_requested = true;
        self.worker_state = WorkerState::Restarting;
        self.sync = Some(SyncStatus::Connecting);
        self.show_toast("Restarting connection…");
        self.dirty = true;
    }

    /// Returns `true` once when the user clicked `[ Restart ]` or ran `Restart connection`.
    pub fn take_worker_restart_request(&mut self) -> bool {
        std::mem::take(&mut self.worker_restart_requested)
    }

    /// Returns the newly logged-in account ID once while the worker is live so the
    /// terminal shell can load and flush `pending-drafts.json` only after `LoggedIn`.
    /// Leaves the request queued if the worker crashed or entered restart backoff before
    /// the load started.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_load_user(&mut self) -> Option<String> {
        if !self.worker_live() {
            return None;
        }
        let wanted = self.pending_drafts_load_user.as_deref()?;
        if !self.is_account(wanted) || self.offline_drafts.is_file_applied_for(wanted) {
            self.pending_drafts_load_user = None;
            return None;
        }
        self.pending_drafts_load_user.take()
    }

    /// Returns `true` once after explicit logout so the terminal shell removes
    /// `pending-drafts.json` and any set-aside or half-written siblings.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_remove_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_drafts_remove_requested)
    }

    /// Current live `search_history` toggle, used when respawning a crashed worker.
    pub fn search_history_enabled(&self) -> bool {
        self.search_history
    }

    /// Clears all in-flight worker request guards and modal busy flags while preserving
    /// user-visible UI state (`composer`, `drafts`, `rooms`, `active`, `threads`, open
    /// modals). Returns which unsent work (files and/or text) was rescued.
    pub(crate) fn clear_in_flight_for_restart(&mut self) -> RestartRescue {
        self.saving.clear();
        self.sends_wait.clear();
        self.confirm_large = None;
        self.timeline.loading_older = false;
        self.timeline.loading_newer = false;
        self.timeline.want_newer = false;
        self.timeline.auto_fill_failed = false;
        self.timeline.empty_forward_batches = 0;
        self.timeline.generation = None;
        self.cancel_viewer_dig();
        // What failed before the restart is asked for afresh, from the first pause.
        self.timeline.older_failed = None;
        self.timeline.older_failures = 0;
        self.pending_jump = None;
        self.pending_date_jump = None;
        self.complete.clear_pending_member_fetch();
        let returned_files = self.return_handed_files_on_restart();
        let restored_edit = self.keep_edits_on_restart();
        let restored_text = self.give_sends_back_on_restart() || restored_edit;
        if self.big_uploads.fail_running_on_restart() {
            self.timeline_rev += 1;
        }
        self.forget_collections();
        self.devices.key_at_work = false;
        self.devices.recovery_request = None;
        self.devices.catch_request = None;
        self.devices.catch_again = false;
        self.devices.fetching = None;
        self.devices.leave_asked = None;
        self.devices.leaving_anyway = false;
        self.devices.retried.clear();
        self.verify.setting_up = false;
        self.verify.flow = None;
        self.verify.newest = 0;
        self.verify.dismissed = None;
        self.verify.unsigned = None;
        self.verify.deferred = false;
        if matches!(
            &self.modal,
            Some(Modal::Verify(popup)) if popup.kind == crate::verify::PopupKind::Flow
        ) {
            self.modal = None;
        }
        self.identities.pending.clear();
        self.identities.watch = None;
        self.keywords.watch = None;
        self.devices.watch = None;
        self.push.reset_session();
        self.bookmarks.waiting.clear();
        self.grant_restarted();
        self.qr_login_restarted();

        if let Some(modal) = &mut self.modal {
            match modal {
                Modal::Recovery(form) => {
                    form.busy = false;
                }
                Modal::New(popup) => popup.stop_waiting(),
                Modal::RoomInfo(popup) => {
                    popup.busy = None;
                    popup.pending = None;
                    popup.give_up_access();
                }
                Modal::UserInfo(popup) => {
                    popup.loading = false;
                    popup.busy = None;
                    popup.pending = None;
                }
                Modal::OwnProfile(popup) => {
                    popup.busy = None;
                    popup.pending = None;
                }
                Modal::Sessions(popup) => match &mut popup.stage {
                    // (Adding a device: `grant_restarted`, above.)
                    crate::devices::SessionStage::List | crate::devices::SessionStage::Grant(_) => {
                    }
                    crate::devices::SessionStage::Rename(rename) => {
                        rename.request = None;
                    }
                    crate::devices::SessionStage::SignOut(sign_out) => {
                        sign_out.request = None;
                    }
                },
                Modal::Keys(popup) => match &mut popup.stage {
                    crate::devices::KeysStage::Status => {}
                    crate::devices::KeysStage::Export(form) => {
                        form.request = None;
                    }
                    crate::devices::KeysStage::Import(form) => {
                        form.request = None;
                    }
                    crate::devices::KeysStage::SetUp(form) => {
                        form.request = None;
                    }
                    crate::devices::KeysStage::Key(shown) => {
                        if let Some(save) = &mut shown.save {
                            save.request = None;
                        }
                    }
                    crate::devices::KeysStage::Catch(form) => {
                        form.request = None;
                    }
                },
                Modal::Keywords(popup) => {
                    popup.pending = None;
                }
                Modal::Pinned(popup) => {
                    popup.loading = false;
                }
                Modal::Threads(popup) => {
                    if popup.load == crate::modal::ThreadsLoad::Loading {
                        popup.load = crate::modal::ThreadsLoad::More;
                        popup.asked = None;
                    }
                }
                Modal::GlobalSearch(search) => {
                    search.searching = false;
                    search.pending_at = None;
                }
                Modal::Stickers(popup) => {
                    popup.loading = false;
                }
                Modal::Collect(crate::app::collect::Popup::Archive(popup)) => {
                    if matches!(
                        popup.stage,
                        crate::app::collect::ArchiveStage::Running { .. }
                    ) {
                        popup.stage = crate::app::collect::ArchiveStage::Failed(
                            "The connection restarted before the archive finished.".to_owned(),
                        );
                    }
                }
                Modal::Collect(crate::app::collect::Popup::CatchUp(popup)) => {
                    if matches!(
                        popup.stage,
                        crate::app::collect::CatchUpStage::Collecting { .. }
                    ) {
                        popup.stage = crate::app::collect::CatchUpStage::Failed(
                            "The connection restarted before messages finished loading.".to_owned(),
                        );
                    }
                }
                Modal::Login(form) => {
                    // (How a login by a code ended stays until it was seen.)
                    if form.code.is_none() {
                        form.busy = None;
                    }
                    form.browser_url = None;
                }
                Modal::Search(bar) => {
                    if bar.digging > 0 {
                        bar.digging = 0;
                        bar.note = Some("connection restarted · Enter tries again");
                    }
                }
                Modal::Emoji(_)
                | Modal::QuickReact(_)
                | Modal::Settings(_)
                | Modal::Verify(_)
                | Modal::Palette(_)
                | Modal::Menu(_)
                | Modal::Keybinds(_)
                | Modal::IgnoredUsers(_)
                | Modal::Report(_)
                | Modal::ReasonConfirm(_)
                | Modal::PollForm(_)
                | Modal::PollVote(_)
                | Modal::Details(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Saved(_)
                | Modal::Gallery(_)
                | Modal::Toast(_) => {}
            }
        }
        RestartRescue {
            returned_files,
            restored_text,
        }
    }

    /// Re-opens the active room/thread with a fresh generation, flushes any unsent draft,
    /// and re-issues active modal watches/fetches (`Devices`, `Manage`, `Keywords`,
    /// `Identity`, `UserInfo`, `Pinned`) after a session or worker restart.
    fn resume_after_restart(&mut self) {
        if !self.chat_closed && self.room().is_some_and(|room| !room.is_pending()) {
            if let Some(root) = self.threads.open_root().map(str::to_owned) {
                self.generation = self.allocate_gen();
                if let Some(room_id) = self.room_id() {
                    self.send_matrix(MatrixCmd::OpenThread {
                        room_id,
                        root,
                        generation: self.generation,
                    });
                }
                self.follow_room_emotes();
            } else {
                self.request_timeline();
            }
            self.request_members_for_open_room();
        }
        if std::mem::take(&mut self.devices.pending_dismiss_hint) {
            self.send_matrix(MatrixCmd::Devices(
                crate::matrix::DevicesCmd::DismissRecoveryHint,
            ));
        }
        self.save_draft();
        self.flush_offline_drafts();
        let user_info_args = match &self.modal {
            Some(Modal::UserInfo(popup)) => Some((popup.user_id.clone(), popup.room_id.clone())),
            _ => None,
        };
        let pinned_room = match &self.modal {
            Some(Modal::Pinned(popup)) => Some(popup.room_id.clone()),
            _ => None,
        };
        match &self.modal {
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                self.devices_watch_begin();
            }
            Some(Modal::RoomInfo(popup)) => {
                let room_id = popup.room_id.clone();
                self.manage(crate::matrix::ManageCmd::Info { room_id });
                self.ask_access();
            }
            Some(Modal::Keywords(_)) => {
                self.reissue_keywords_watch();
            }
            _ => {}
        }
        if let Some((user_id, room_id)) = user_info_args {
            let req = self.next_user_info_request();
            if let Some(Modal::UserInfo(popup)) = &mut self.modal {
                popup.request = req;
                popup.loading = true;
            }
            self.send_matrix(MatrixCmd::FetchUserProfile {
                request: req,
                user_id,
                room_id,
            });
        }
        if let Some(room_id) = pinned_room {
            if let Some(Modal::Pinned(popup)) = &mut self.modal {
                popup.loading = true;
            }
            self.send_matrix(MatrixCmd::FetchPinned { room_id });
        }
        self.identity_watch();
    }

    /// Nothing of a previous session may linger behind the login form.
    ///
    /// Every field of the app is named here, so that a new one has to be placed: either it
    /// goes with the session, or it stays (`_`), in the group that says why.
    pub(crate) fn reset_session(&mut self) {
        // First: what follows asks the shell to stop things.
        self.forget_os_requests();
        // The sound and video belong to a room of the session, and so does a recording.
        self.stop_audio();
        self.drop_video();
        // So do the transcripts and translations: they are the account's messages.
        self.forget_notes();
        // So do a summary that is being made and an archive that is being written.
        self.forget_collections();
        self.cancel_recording();
        let Self {
            // What goes with the session, or in part.
            session_unsaved,
            earlier_stores,
            session_restarting,
            worker_state,
            worker_restarted,
            fs_queries,
            pending_pastes,
            rooms,
            active,
            sidebar,
            timeline,
            composer,
            compose_mode,
            modal,
            asking,
            matrix,
            sync,
            sync_trouble,
            user_id,
            own_profile,
            recovery_prompted,
            recovery_due,
            first_room,
            chat_closed,
            active_from,
            mention_from,
            room_history,
            edit_stash,
            typing_sent,
            history_run,
            pending_copy,
            count_notices,
            detailed_notices,
            counted_notices,
            push,
            previews,
            spaces,
            space,
            space_at,
            space_rooms,
            shown_notices,
            logged_out,
            session_started,
            pending_notices,
            saving,
            saved,
            confirm_large,
            row_cache,
            verify,
            toast,
            toast_truncated,
            toast_room,
            tell_later,
            images,
            threads,
            attach,
            big_uploads,
            waited,
            queued,
            sends_wait,
            edits,
            drafts,
            offline_drafts,
            #[cfg(not(target_family = "wasm"))]
            pending_drafts_load_user,
            unread,
            complete,
            manage,
            replaced,
            search_gen,
            pending_jump,
            pending_date_jump,
            rooms_received,
            caught_up,
            ignored_users,
            user_search_gen,
            user_search_debounce,
            dir_search_gen,
            dir_search_debounce,
            devices,
            keywords,
            identities,
            bookmarks,
            recent_emoji,
            emotes,
            gallery_behind,
            timeline_viewer,
            ringing_call,
            clicks,
            os_requests,
            audio,
            video,

            // Ended above, by functions of their own. The rest of them is of the settings and
            // of what this machine or browser can do.
            notes: _,
            collect: _,

            // Where the app runs, and what was found out about it.
            platform: _,
            browser_login: _,
            key_bar: _,
            coarse_pointer: _,
            preview_commit: _,
            update_banner: _,
            page_note: _,
            crash_note: _,
            crash_pill_hidden: _,
            crash_note_this_run: _,
            is_demo: _,
            window_focused: _,
            focus_lost_at: _,
            clock_seen: _,
            found: _,
            notification_permission: _,
            today: _,
            date_clock: _,
            screen: _,
            truecolor: _,
            no_color: _,
            probes: _,
            storage: _,

            // The settings and the theme: this device's, whoever is logged in.
            esc_closes_chat: _,
            rooms_bar: _,
            typing_notices: _,
            read_receipts: _,
            do_not_disturb: _,
            window_title: _,
            read_markers: _,
            remove_picture_metadata: _,
            search_history: _,
            mouse: _,
            notify_mode: _,
            notify_mode_on: _,
            notify_auto: _,
            notification_preview: _,
            room_previews: _,
            link_previews: _,
            date_style: _,
            skin_tone: _,
            big_emoji: _,
            animated_images: _,
            quick_reactions_config: _,
            phone_enter: _,
            text_size: _,
            record_voice: _,
            download_dir: _,
            notification_click_command: _,
            keymap: _,
            config_stored: _,
            color_scheme: _,
            base_theme: _,
            theme_dark: _,
            theme_light: _,
            wanted_theme: _,
            config_theme: _,
            config_theme_dark: _,
            config_theme_light: _,
            theme: _,
            theme_names: _,

            // They count on, so that nothing late is taken for the next session's.
            modal_gen: _,
            next_paste_id: _,
            user_info_requests: _,
            generation: _,
            next_gen: _,
            doctor_generation: _,
            theme_rev: _,
            timeline_rev: _,

            // Where the user's hands are: the login form, too, must know that somebody was
            // just typing. (`field_place` and `keys_went` may hold the ids of a room and of
            // its open thread, until the next input. They are the only ones that do: `asked`
            // is a key, for 0.7 s.)
            focus: _,
            help_open: _,
            help_lines: _,
            enter_moved: _,
            moved_by: _,
            asked: _,
            key_bar_latch: _,
            dragging_splitter: _,
            typing_from: _,
            keys_went: _,
            field_taken: _,
            field_stale: _,
            field_place: _,

            // Of the last frame: made anew with the next.
            composer_view: _,
            title_written: _,
            hits,
            video_bottom_rows: _,
            backdrop_dim: _,
            jumbo: _,
            overlay_cutouts: _,
            browser_quick_react: _,
            repaint: _,
            dirty: _,

            // For the shell, which takes them at its next turn, before it hears of any event.
            should_quit: _,
            suspend_requested: _,
            editor_request: _,
            #[cfg(not(target_family = "wasm"))]
                pending_drafts_remove_requested: _,

            // Set by a logout and by the worker's end, and taken back by the next login
            // (`explicit_logout`) or by the next worker ([`Self::attach_worker`]).
            explicit_logout,
            worker_crashing: _,
            crash_unsure,
            direct_retries,
            worker_restart_requested: _,

            // For the login to come: what the user named at the start of the program.
            startup_target: _,
            startup_room: _,
            startup_missing_since: _,
            startup_room_wait: _,
            // The account's, but not the session's: the room to open again after a reload. It
            // stays where the same login goes on, and goes where that is over (`NeedLogin`,
            // `forget_what_the_account_kept`).
            reopen_room: _,
            // Written with the first room that the next list of rooms opens.
            auto_opened: _,
        } = self;
        // What ran of them was stopped above.
        audio.reset_session();
        video.reset_session();
        rooms.clear();
        // They stand for the rooms and messages by their positions (see `drawn`).
        hits.clear();
        // The whole list kept for a replaced room that was open would list them again.
        *replaced = Default::default();
        *active = 0;
        // The next session starts as every one does: its first room opens by itself.
        *chat_closed = false;
        *first_room = Default::default();
        *active_from = None;
        *mention_from = None;
        room_history.clear();
        *timeline = TimelineState::default();
        composer.take();
        *compose_mode = ComposeMode::Normal;
        *edit_stash = None;
        *typing_sent = None;
        *threads = Default::default();
        *user_id = None;
        *recovery_prompted = false;
        *recovery_due = false;
        *session_unsaved = false;
        *earlier_stores = 0;
        // (Not that the user is typing: none of it is for the login form that opens now.)
        *verify = crate::verify::VerifyState {
            last_key: verify.last_key,
            ..Default::default()
        };
        tell_later.clear();
        *logged_out = true;
        spaces.clear();
        *space = None;
        *space_at = None;
        space_rooms.clear();
        sidebar.reset_session();
        *session_started = None;
        pending_notices.clear();
        // So do the icon files of its desktop notifications, the shell's.
        os_requests.push(OsRequest::ClearNoticeIcons);
        count_notices.clear();
        detailed_notices.clear();
        counted_notices.clear();
        shown_notices.clear();
        *row_cache = None;
        *session_restarting = false;
        if matrix.is_some() {
            // A respawned worker that landed on login/reauth/blocked is running and
            // awaiting user input, not still restarting.
            *worker_state = WorkerState::Running;
            *worker_restarted = false;
        }
        #[cfg(not(target_family = "wasm"))]
        {
            *pending_drafts_load_user = None;
        }
        fs_queries.clear_all();
        saving.clear();
        saved.clear();
        *confirm_large = None;
        *asking = Default::default();
        images.clear();
        previews.clear();
        attach.clear();
        // The worker stops them with the session.
        big_uploads.clear();
        *waited = Default::default();
        *queued = Default::default();
        crash_unsure.clear();
        direct_retries.clear();
        sends_wait.clear();
        edits.end(*explicit_logout);
        drafts.clear();
        offline_drafts.clear_owner_if_empty();
        *unread = Default::default();
        *complete = Default::default();
        manage.reset_session();
        *own_profile = None;
        pending_pastes.clear();
        *pending_jump = None;
        *pending_date_jump = None;
        *rooms_received = false;
        *caught_up = false;
        *search_gen += 1;
        // The next session's worker says again how far its fetch is.
        *history_run = crate::matrix::HistoryRun::Off;
        ignored_users.clear();
        bump_search_gen(user_search_gen, user_search_debounce);
        bump_search_gen(dir_search_gen, dir_search_debounce);
        devices.reset_session();
        // A copy not sent yet may be the account's recovery key: wiped as it goes.
        *pending_copy = None;
        keywords.reset_session();
        push.reset_session();
        identities.reset();
        bookmarks.reset_session();
        *recent_emoji = Default::default();
        *emotes = Default::default();
        *ringing_call = None;
        clicks.reset_session();
        if let Some(Modal::New(popup)) = modal {
            popup.clear_user_search();
            popup.clear_dir_search();
            // What was written to somebody goes with the account it was written from
            // (`keep_begun_chat` has it if that account did not log out).
            popup.stop_waiting();
            popup.message.clear();
        }
        if modal.as_ref().is_some_and(Self::closes_with_the_session) {
            *modal = None;
        }
        *gallery_behind = None;
        *timeline_viewer = None;
        *toast = None;
        *toast_truncated = false;
        *toast_room = None;
        *sync = Some(SyncStatus::Stopped);
        *sync_trouble = None;
    }

    /// Popups that show the session's rooms or messages go with it. Every popup is named, so
    /// that a new one has to be placed.
    fn closes_with_the_session(modal: &Modal) -> bool {
        match modal {
            Modal::GlobalSearch(_)
            | Modal::IgnoredUsers(_)
            | Modal::Report(_)
            | Modal::Pinned(_)
            | Modal::ReasonConfirm(_)
            | Modal::Sessions(_)
            | Modal::Keys(_)
            | Modal::UserInfo(_)
            | Modal::OwnProfile(_)
            | Modal::PollForm(_)
            | Modal::PollVote(_)
            | Modal::Stickers(_)
            | Modal::Emoji(_)
            | Modal::QuickReact(_)
            | Modal::Details(_)
            | Modal::Threads(_)
            | Modal::Keywords(_)
            | Modal::Identities(_)
            | Modal::Saved(_)
            // (What ran for an archive or a catch-up was forgotten before.)
            | Modal::Collect(_)
            | Modal::Gallery(_)
            | Modal::Toast(_) => true,
            // Whoever ends a session closes these before, or opens the login form in their
            // place.
            Modal::Login(_)
            | Modal::Recovery(_)
            | Modal::New(_)
            | Modal::RoomInfo(_)
            | Modal::Settings(_)
            | Modal::Verify(_)
            | Modal::Palette(_)
            | Modal::Menu(_)
            | Modal::Keybinds(_)
            | Modal::Search(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_) => false,
        }
    }

    fn set_focus(&mut self, pane: Pane) {
        self.sidebar.filter_active = false;
        self.sidebar.filter_opened = false;
        if self.chat_closed {
            // No chat is open: there are no messages and no composer to go to, and
            // the list's cursor stays where the user has it.
            self.focus = Pane::Sidebar;
            if self.composer.set_selection(None) {
                self.dirty = true;
            }
            self.timeline.selected = None;
            self.sidebar.reveal_cursor = true;
            self.sync_completion();
            return;
        }
        self.focus = pane;
        if pane != Pane::Composer && self.composer.set_selection(None) {
            self.dirty = true;
        }
        match pane {
            Pane::Timeline => {
                // While reading older messages, focusing the pane (a click on empty
                // space, Tab) must not pull the view back to the newest message.
                if self.timeline.scroll == 0 {
                    if self.timeline.selected.is_none() {
                        self.timeline.selected = self.find_selectable(usize::MAX, false);
                    }
                    self.timeline.reveal_selected = true;
                }
            }
            Pane::Sidebar => {
                self.timeline.selected = None;
                let open = self.open_index();
                if let Some(at) = self.visible_rooms().iter().position(|i| Some(*i) == open) {
                    self.sidebar.cursor = at;
                }
                self.sidebar.reveal_cursor = true;
            }
            Pane::Composer => self.timeline.selected = None,
        }
        self.sync_completion();
    }

    /// Makes the room at `index` the open one. `opened`: the user opens the room,
    /// which starts its "new" line afresh also if it is the open one already; a
    /// jump to a message leaves the line of the room it stays in alone.
    pub(super) fn switch_room_state(&mut self, index: usize, opened: bool) {
        if index >= self.rooms.len() {
            return;
        }
        self.composer.set_selection(None);
        self.auto_opened = false;
        // Whatever opens a room: the key for the newest active room starts afresh
        // (it notes its own room after this).
        self.active_from = None;
        self.mention_from = None;
        // With no chat open every room is another one, the one that was left too.
        let other = Some(index) != self.open_index();
        let fresh = opened || other;
        if other {
            self.pending_date_jump = None;
            if let Some(open) = self.open_index()
                && let Some(prev) = self.rooms.get(open)
                && prev.id != self.rooms[index].id
            {
                let prev_id = prev.id.clone();
                self.record_room_history(prev_id);
            }
            self.leave_open_room();
            let new_id = self.rooms[index].id.clone();
            let draft = std::mem::take(&mut self.rooms[index].draft);
            self.composer.set_text(&draft);
            self.restore_room_marks(&new_id);
        }
        self.active = index;
        self.chat_closed = false;
        // Before the count is cleared: it helps to place the "new" line.
        if fresh {
            self.places_leave_messages();
            self.begin_unread_line();
        }
        self.rooms[index].unread = 0;
        self.rooms[index].bold = false;
        self.rooms[index].mention = false;
        self.rooms[index].mentions = 0;
        // Opening a room that was marked as unread by hand is reading it.
        self.clear_marked_unread(index);
        let opened_id = self.rooms[index].id.clone();
        self.clear_room_notice_cooldown(&opened_id);
        self.sidebar.filter.clear();
        self.evict_inactive_room_messages();
        self.request_members_for_open_room();
    }

    /// What is being written in the open room stays with it when the room is left,
    /// for another room or for none: the typing notice is taken back, the unsent text
    /// goes to the store and waits with the room, an edit is given up.
    fn leave_open_room(&mut self) {
        self.fs_queries.pending_send = None;
        // What plays belongs to the room (a video played from the gallery is the
        // gallery's). A recording ends here and waits in the conversation it was
        // begun in.
        self.stop_audio();
        self.close_room_video();
        self.close_timeline_viewer();
        self.stop_recording();
        if self.typing_sent.take().is_some()
            && let Some(room_id) = self.room_id()
        {
            self.send_matrix(MatrixCmd::Typing {
                room_id,
                typing: false,
            });
        }
        self.settle_draft();
        let draft = self.composer.take();
        if let Some(room) = self.open_index().and_then(|open| self.rooms.get_mut(open)) {
            let old_id = room.id.clone();
            room.draft = draft;
            self.save_room_marks(&old_id);
        }
        if self.images.browser_pictures() {
            self.images.release_inline_bitmaps();
        }
    }

    /// Closes the chat: no room is open afterwards, and the room list has the focus
    /// with its cursor on the room that was left. What was being written there waits
    /// for the return as after a room switch. Nothing of the room is on screen from
    /// here on, so nothing in it is read (no receipt goes out, and a message there
    /// notifies like one anywhere else) until a room is opened again.
    fn close_chat(&mut self) {
        let Some(left) = self.open_index() else {
            return;
        };
        if let Some(room) = self.rooms.get(left) {
            let left_id = room.id.clone();
            self.record_room_history(left_id);
        }
        self.cancel_pending_jump();
        self.pending_date_jump = None;
        // A thread belongs to its room.
        self.leave_thread();
        self.leave_open_room();
        self.chat_closed = true;
        self.auto_opened = false;
        self.active_from = None;
        self.mention_from = None;
        self.timeline = TimelineState::default();
        self.row_cache = None;
        self.places_leave_messages();
        self.timeline_rev += 1;
        self.no_unread_line();
        // A new generation: late updates for the room are dropped from here on. The
        // worker stops making them.
        self.generation = self.allocate_gen();
        self.send_matrix(MatrixCmd::CloseRoom);
        // The room list is shown also where it was put away or the window is narrow:
        // with the focus, it is the one pane there is.
        self.set_focus(Pane::Sidebar);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == left) {
            self.sidebar.cursor = at;
        }
        // Everything moves: the chat makes way.
        self.repaint = true;
        // A replaced room kept in the list while it was open is left now.
        self.hide_left_replaced();
        self.evict_inactive_room_messages();
    }

    fn open_room(&mut self, index: usize) {
        if index >= self.rooms.len() {
            return;
        }
        self.cancel_pending_jump();
        // A thread belongs to its room; picking a room (even the same one) leaves it.
        self.leave_thread();
        self.switch_room_state(index, true);
        self.timeline = TimelineState::default();
        self.row_cache = None;
        self.timeline_rev += 1;
        // Its big uploads show at once, before its timeline comes again: their stand-ins
        // were taken out of its messages while another room was open.
        self.show_big_uploads();
        self.request_timeline();
        self.set_focus(Pane::Composer);
    }

    /// The display label of the space at `at` ("Parent › Child" for sub-spaces).
    pub(crate) fn space_display_name(&self, at: usize) -> Option<String> {
        let space = self.spaces.get(at)?;
        if space.level == 0 {
            return Some(space.name.clone());
        }
        match self.spaces[..at].iter().rev().find(|s| s.level == 0) {
            Some(parent) => Some(format!("{} › {}", parent.name, space.name)),
            None => Some(space.name.clone()),
        }
    }

    /// The name of the selected space, for the room list's header. A space inside
    /// another is shown with its parent, so it is clear where it sits.
    pub(crate) fn space_name(&self) -> Option<String> {
        self.space_display_name(self.space_at?)
    }

    fn space_room_ids(&self, at: usize) -> std::collections::HashSet<&str> {
        let mut ids = std::collections::HashSet::new();
        let Some(space) = self.spaces.get(at) else {
            return ids;
        };
        ids.extend(space.rooms.iter().map(String::as_str));
        // A top-level space lists only what is directly in it; the rooms of the
        // spaces inside it follow in the list and belong to the view as well,
        // deduplicated so shared rooms inside the tree count once.
        if space.level == 0 {
            for inner in self.spaces[at + 1..].iter().take_while(|s| s.level > 0) {
                ids.extend(inner.rooms.iter().map(String::as_str));
            }
        }
        ids
    }

    fn aggregate_space_unread(&self, include: impl Fn(&Room) -> bool) -> crate::model::SpaceUnread {
        let mut out = crate::model::SpaceUnread::default();
        for room in &self.rooms {
            if room.muted || !include(room) {
                continue;
            }
            if room.shows_unread() {
                out.unread = true;
            }
            out.notifications = out.notifications.saturating_add(u64::from(room.unread));
            out.mention |= room.mention;
        }
        out
    }

    /// Aggregated unread state across all non-muted rooms.
    pub(crate) fn all_spaces_unread(&self) -> crate::model::SpaceUnread {
        self.aggregate_space_unread(|_| true)
    }

    /// Unread state for the space at `at` (sub-spaces count into their level-0 parent
    /// without internal double-counting; muted rooms excluded).
    pub(crate) fn space_unread(&self, at: usize) -> crate::model::SpaceUnread {
        let ids = self.space_room_ids(at);
        self.aggregate_space_unread(|room| ids.contains(room.id.as_str()))
    }

    /// Aggregated unread state for the currently selected space, if any.
    pub(crate) fn selected_space_unread(&self) -> Option<crate::model::SpaceUnread> {
        self.space_at.map(|at| self.space_unread(at))
    }

    /// Unread state for rooms in other spaces outside the currently selected space
    /// (muted rooms excluded). Empty when "All rooms" is active.
    pub(crate) fn other_spaces_unread(&self) -> crate::model::SpaceUnread {
        if self.space_at.is_none() {
            return crate::model::SpaceUnread::default();
        }
        let mut other_ids = std::collections::HashSet::new();
        for space in &self.spaces {
            for id in &space.rooms {
                if !self.space_rooms.contains(id.as_str()) {
                    other_ids.insert(id.as_str());
                }
            }
        }
        self.aggregate_space_unread(|room| other_ids.contains(room.id.as_str()))
    }

    /// Narrows the room list to the space at this position in `spaces` (`None`: all
    /// rooms). By position, not id: a space inside two others is listed twice.
    pub(crate) fn select_space(&mut self, at: Option<usize>) {
        self.set_space(at);
        self.sidebar.cursor = 0;
        self.sidebar.scroll = 0;
        self.sidebar.reveal_cursor = true;
    }

    fn set_space(&mut self, at: Option<usize>) {
        self.space_rooms.clear();
        self.space = None;
        self.space_at = None;
        let Some(at) = at.filter(|at| *at < self.spaces.len()) else {
            return;
        };
        self.space_rooms = self
            .space_room_ids(at)
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.space = Some(self.spaces[at].id.clone());
        self.space_at = Some(at);
    }

    fn toggle_sidebar_filter(&mut self, unread: bool) {
        let cursor_id = self.cursor_room().map(|r| self.rooms[r].id.clone());
        if unread {
            self.sidebar.unread_only = !self.sidebar.unread_only;
        } else {
            self.sidebar.people_only = !self.sidebar.people_only;
        }
        let visible = self.visible_rooms();
        if let Some(id) = cursor_id
            && let Some(pos) = visible.iter().position(|&i| self.rooms[i].id == id)
        {
            self.sidebar.cursor = pos;
        } else {
            self.sidebar.cursor = self.sidebar.cursor.min(visible.len().saturating_sub(1));
        }
        self.sidebar.reveal_cursor = true;
    }

    /// Alt-S and the arrows in the room list: all rooms, then each space in turn.
    fn step_space(&mut self, delta: isize) {
        if self.spaces.is_empty() {
            self.show_toast("You are not in any space");
            return;
        }
        // Position 0 is "all rooms".
        let count = self.spaces.len() as isize + 1;
        let at = self.space_at.map_or(0, |i| i as isize + 1);
        let next = (at + delta).rem_euclid(count);
        self.select_space((next > 0).then(|| next as usize - 1));
    }

    fn apply_spaces(&mut self, spaces: Vec<crate::matrix::SpaceSummary>) {
        // The selected space again, where it is now: at the same place if it still
        // is that space, else wherever it went. Gone means all rooms.
        let selected = self.space.take();
        let was_at = self.space_at.take();
        let shown_listed = match &self.modal {
            Some(Modal::RoomInfo(info)) => self.spaces.iter().any(|s| s.id == info.room_id),
            _ => false,
        };
        self.spaces = spaces;
        let at = selected.and_then(|id| {
            was_at
                .filter(|at| self.spaces.get(*at).is_some_and(|s| s.id == id))
                .or_else(|| self.spaces.iter().position(|s| s.id == id))
        });
        // A background update does not move the list under the user.
        self.set_space(at);
        let last = self.visible_rooms().len().saturating_sub(1);
        self.sidebar.cursor = self.sidebar.cursor.min(last);
        // First the new selection, which an open room info then follows.
        self.select_pending_space();
        self.follow_spaces(shown_listed);
    }

    /// Ctrl-↑/↓: opens the neighbouring room in the list, wrapping at the ends, and
    /// leaves the focus where it was.
    fn step_room(&mut self, delta: isize) {
        let rooms = self.visible_rooms();
        if rooms.is_empty() {
            return;
        }
        // With no chat open the list's cursor is what there is to step from.
        let from = match self.open_index() {
            Some(open) => rooms.iter().position(|index| *index == open),
            None => Some(self.sidebar.cursor.min(rooms.len() - 1)),
        };
        let next = match from {
            Some(at) => (at as isize + delta).rem_euclid(rooms.len() as isize) as usize,
            None => 0,
        };
        // The focus the user chose stays; the one the closed chat left in the room
        // list was not chosen, and the room that opens is to be seen.
        let focus = (!self.chat_closed).then_some(self.focus);
        let opened = rooms[next];
        self.open_room(opened);
        // The list follows, so the open room is always in view.
        self.sidebar.cursor = self
            .visible_rooms()
            .iter()
            .position(|index| *index == opened)
            .unwrap_or(0);
        self.sidebar.reveal_cursor = true;
        if let Some(focus) = focus
            && focus != Pane::Composer
        {
            self.set_focus(focus);
        }
    }

    fn move_sidebar_cursor(&mut self, delta: isize) {
        let count = self.visible_rooms().len();
        if count == 0 {
            return;
        }
        let current = self.sidebar.cursor.min(count - 1) as isize;
        self.sidebar.cursor = (current + delta).clamp(0, count as isize - 1) as usize;
        self.sidebar.reveal_cursor = true;
    }

    fn send(&mut self) {
        // Nothing is sent from under a recording: it is ended first, on purpose.
        if self.recording_refuses_send() || self.edit_back_refuses_send() {
            return;
        }
        // Nor a stored draft that came into the composer in this very moment.
        match self.hold_unseen_draft() {
            drafts::Hold::Nothing => self.send_composer(),
            drafts::Hold::Enter => {}
            drafts::Hold::Draft(before) => {
                self.send_composer();
                self.undo_hold(*before);
            }
        }
    }

    /// Sends what is in the composer, or does what a command there says. If it cannot go it
    /// stays, and the user is told why.
    fn send_composer(&mut self) {
        // A room command does what it says (and waits while a message is edited).
        if self.room_command() {
            return;
        }
        // An `/upload` command attaches; with files waiting, Enter sends those. An
        // edit comes first: its text is a message, and files wait until it is done.
        if !matches!(self.compose_mode, ComposeMode::Edit(_))
            && (self.upload_command()
                || self.poll_command()
                || self.sticker_command()
                || self.send_attachments())
        {
            return;
        }
        let Some(room_id) = self.room().map(|room| room.id.clone()) else {
            return;
        };
        if self.composer.text().trim().is_empty() {
            return;
        }
        if let Some(hint) = self
            .room()
            .filter(|room| room.is_pending())
            .map(|room| room.kind.pending_hint())
        {
            self.show_toast(hint);
            return;
        }
        let outgoing = match self.format_outgoing(self.composer.text()) {
            // The draft stays, so a typo in a command is easy to fix.
            Outgoing::Rejected(reason) => return self.show_toast(reason),
            outgoing @ (Outgoing::Text { .. }
            | Outgoing::Emote { .. }
            | Outgoing::Notice { .. }) => outgoing,
        };

        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; your message is kept");
                return;
            }
            // Numbered, so that the answer finds its text: until the send queue holds
            // the message, the text stays the stored draft (`Self::draft_queued`).
            let send = self.drafts.next_send();
            let command = match self.compose_mode {
                ComposeMode::Normal => MatrixCmd::Send {
                    send,
                    room_id,
                    message: outgoing,
                    reply_to: None,
                },
                ComposeMode::Reply(i) => {
                    match self.messages().get(i).and_then(|m| m.item.clone()) {
                        Some(ItemRef::Event(event_id)) => MatrixCmd::Send {
                            send,
                            room_id,
                            message: outgoing,
                            reply_to: Some(event_id),
                        },
                        _ => return self.show_toast("That message has not been sent yet"),
                    }
                }
                ComposeMode::Edit(i) => match self.messages().get(i).and_then(|m| m.item.clone()) {
                    Some(item) => MatrixCmd::Edit {
                        send,
                        room_id,
                        item,
                        message: outgoing,
                    },
                    None => return self.show_toast("That message cannot be edited"),
                },
            };
            if matches!(&command, MatrixCmd::Edit { item, .. } if self.too_many_edits(item)) {
                return;
            }
            let mut handed = false;
            if matches!(command, MatrixCmd::Send { .. })
                && let Some(scope) = self.attach_scope()
            {
                let text = self.composer.text().to_owned();
                self.hand_draft(drafts::Hand::Text(send), scope, text);
                handed = true;
            }
            if let MatrixCmd::Edit { item, .. } = &command {
                self.hand_edit(send, item.clone());
            }
            self.composer.take();
            self.clear_completion_marks();
            if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                // The draft that waited behind the edit is back, and still unsent.
                self.end_edit();
            } else if self.restore_aside_draft() {
                // The saved draft kept aside for a slash command is back, and still unsent.
                self.note_draft();
            } else {
                self.forget_sent_draft();
            }
            // Stored before it goes, if it is not yet (typed within the pause before a
            // draft is stored), as the caption of files is: until the send queue holds
            // it, it is the draft, above what is left. Before the send, so that the store
            // never has it after the send queue does.
            if handed {
                self.save_draft();
            }
            self.send_matrix(command);
            // Whoever writes in a room has read it.
            if let Some(open) = self.open_index() {
                self.clear_marked_unread(open);
            }
            self.compose_mode = ComposeMode::Normal;
            if self.timeline.detached {
                self.return_to_live();
            } else {
                self.timeline.scroll = 0;
            }
            return;
        }

        // Demo mode: everything happens locally.
        self.composer.take();
        self.clear_completion_marks();
        let mode = self.compose_mode;
        if matches!(mode, ComposeMode::Edit(_)) {
            self.end_edit();
        } else {
            self.restore_aside_draft();
        }
        self.compose_mode = ComposeMode::Normal;
        let (body, html, mentions, kind) = match outgoing {
            Outgoing::Emote {
                plain,
                html,
                mentions,
            } => (plain, html, mentions, MsgKind::Emote),
            Outgoing::Notice {
                plain,
                html,
                mentions,
            } => (plain, html, mentions, MsgKind::Notice),
            Outgoing::Text {
                plain,
                html,
                mentions,
            } => (plain, html, mentions, MsgKind::Text),
            Outgoing::Rejected(_) => return,
        };
        let mut message = Message {
            sender: OWN_NAME.to_owned(),
            time: "now".to_owned(),
            day: "Today".to_owned(),
            body,
            html,
            mentions,
            kind,
            own: true,
            ..Message::default()
        };
        match mode {
            ComposeMode::Edit(i) if i < self.messages().len() => {
                if let Some(target) = self.messages_mut().and_then(|m| m.get_mut(i)) {
                    target.body = message.body;
                    target.html = message.html;
                    target.mentions = message.mentions;
                    target.kind = message.kind;
                    target.edited = true;
                }
            }
            ComposeMode::Reply(i) if i < self.messages().len() => {
                let target = &self.messages()[i];
                // Named as the quote will be once the server has it (see `convert`).
                message.reply_to = Some((target.sender_name().into_owned(), target.body.clone()));
                self.push_message(message);
            }
            ComposeMode::Normal | ComposeMode::Reply(_) | ComposeMode::Edit(_) => {
                self.push_message(message)
            }
        }
        self.timeline.scroll = 0;
    }

    /// Keeps the room informed about whether we are typing. Called after every change
    /// to the draft; repeats the notice every few seconds while typing continues,
    /// because servers let it expire.
    fn update_typing(&mut self) {
        const REPEAT: Duration = Duration::from_secs(4);
        let text = self.composer.text();
        // Commands are not messages, and nothing is typed "to" an invitation.
        let typing = self.typing_notices
            && self.worker_live()
            && !text.trim().is_empty()
            // Correcting an old message is not "typing a message".
            && !matches!(self.compose_mode, ComposeMode::Edit(_))
            && (!text.starts_with('/')
                || text.starts_with("//")
                || text.starts_with("/me ")
                || text.starts_with("/notice "))
            && self
                .room()
                .is_some_and(|room| !room.is_pending());
        let due = self.typing_sent.is_none_or(|sent| sent.elapsed() >= REPEAT);
        // Typed by the input being handled, in the same conversation: others see
        // "typing" only while the user types.
        let typed = self.typing_from.is_some_and(|(place, text)| {
            let (place_now, text_now) = self.composer_mark();
            place == place_now && text != text_now
        });
        let Some(room_id) = self.room_id() else {
            return;
        };
        if typing && typed && due {
            self.typing_sent = Some(Instant::now());
            self.send_matrix(MatrixCmd::Typing {
                room_id,
                typing: true,
            });
        } else if !typing && self.typing_sent.take().is_some() {
            self.send_matrix(MatrixCmd::Typing {
                room_id,
                typing: false,
            });
        }
    }

    /// Where the composer writes (the conversation, and whether it edits a message) and
    /// what it holds, each as a number: what changes the second but not the first between
    /// two looks was typed (or put back, which says so: `typing_from`).
    fn composer_mark(&self) -> (u64, u64) {
        use std::hash::{Hash, Hasher};
        let mut place = std::hash::DefaultHasher::new();
        self.attach_scope().hash(&mut place);
        matches!(self.compose_mode, ComposeMode::Edit(_)).hash(&mut place);
        let mut text = std::hash::DefaultHasher::new();
        self.composer.text().hash(&mut text);
        (place.finish(), text.finish())
    }

    /// Opens the `n`th link of a message in the system browser.
    /// Opens room `index` of the list, leaving a space that does not hold it, with the
    /// list's cursor on it.
    pub(super) fn show_room(&mut self, index: usize) {
        let Some(room_id) = self.rooms.get(index).map(|room| room.id.clone()) else {
            return;
        };
        if self.space.is_some() && !self.space_rooms.contains(&room_id) {
            self.select_space(None);
        }
        self.open_room(index);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    const MAX_ROOM_HISTORY: usize = 32;
    /// Maximum number of rooms whose `Room::messages` vectors stay populated in browser
    /// memory (matching the worker's `KEEP_TIMELINES = 3` on wasm32). Native terminals
    /// retain room messages across switches so reopening a room shows its cached lines
    /// immediately while the worker refreshes (`H3-6`).
    const BROWSER_KEPT_ROOM_MESSAGES: usize = 3;

    /// Evicts cached `Room::messages` from least-recently-visited inactive rooms in the
    /// browser when connected to a live worker (never on native terminals or in demo
    /// mode), keeping the currently open room and the most recently visited rooms up to
    /// [`Self::BROWSER_KEPT_ROOM_MESSAGES`]. Inactive rooms left mid-upload drop their
    /// regular timeline messages and retain only active outgoing upload messages (`H3-5`).
    fn evict_inactive_room_messages(&mut self) {
        if !self.platform.is_browser() || self.matrix.is_none() {
            return;
        }
        let limit = Self::BROWSER_KEPT_ROOM_MESSAGES;
        let mut keep = std::collections::HashSet::with_capacity(limit);
        if let Some(open) = self.open_index()
            && let Some(room) = self.rooms.get(open)
        {
            keep.insert(room.id.clone());
        }
        for id in self.room_history.iter().rev() {
            if keep.len() >= limit {
                break;
            }
            if self.rooms.iter().any(|room| room.id == *id) {
                keep.insert(id.clone());
            }
        }
        for room in &mut self.rooms {
            if room.messages.is_empty() || keep.contains(&room.id) {
                continue;
            }
            room.messages.retain(|m| {
                m.state == SendState::Sending
                    && m.local.is_none()
                    && (m.upload.is_some() || m.file.is_some() || m.image.is_some())
            });
            room.messages.shrink_to_fit();
        }
    }

    /// Records `room_id` at the back of the visited-room history, deduplicated and capped.
    pub(super) fn record_room_history(&mut self, room_id: String) {
        self.room_history.retain(|id| id != &room_id);
        self.room_history.push(room_id);
        if self.room_history.len() > Self::MAX_ROOM_HISTORY {
            let excess = self.room_history.len() - Self::MAX_ROOM_HISTORY;
            self.room_history.drain(..excess);
        }
    }

    /// Index in `self.rooms` of the most recently visited room other than the open one,
    /// automatically skipping left/missing rooms.
    pub(super) fn last_room_index(&self) -> Option<usize> {
        let current = self.room_id();
        self.room_history.iter().rev().find_map(|id| {
            if current.as_deref() == Some(id.as_str()) {
                return None;
            }
            self.rooms.iter().position(|room| room.id == *id)
        })
    }

    /// Switches back to the last visited room, exiting any space filter that hides it.
    pub(super) fn open_last_room(&mut self) {
        match self.last_room_index() {
            Some(index) => self.show_room(index),
            None => self.show_toast("No previous room"),
        }
    }

    pub(super) fn find_joined_room(&self, target: &str) -> Option<usize> {
        self.rooms.iter().position(|room| {
            !room.is_pending() && (room.id == target || room.alias.as_deref() == Some(target))
        })
    }

    fn open_link(&mut self, message: usize, n: usize) -> bool {
        let link = self.messages().get(message).and_then(|m| {
            crate::rich::Rich::of(m.html.as_deref(), &m.body)
                .links
                .into_iter()
                .nth(n)
        });
        let Some(url) = link else {
            return false;
        };
        if !self.try_open_matrix_link(&url) {
            if !self.is_demo() {
                self.open_externally(url.clone());
            }
            self.show_toast(format!("Opening {url}"));
        }
        true
    }

    fn try_open_matrix_link(&mut self, url: &str) -> bool {
        if !crate::manage::is_matrix_link(url) {
            return false;
        }
        if matches!(self.modal, Some(Modal::Search(_))) {
            self.close_search();
        }
        match crate::manage::parse_address(url) {
            Ok(crate::manage::Address::Event { room, event, .. }) => {
                if let Some(index) = self
                    .find_joined_room(&room)
                    .or_else(|| self.reveal_replaced(&room))
                {
                    let room_id = self.rooms[index].id.clone();
                    self.jump_to_event(room_id, event, None);
                } else {
                    self.show_toast("Join this room before jumping to a message in it");
                }
            }
            Ok(crate::manage::Address::Room { target, via }) => {
                if let Some(index) = self
                    .find_joined_room(&target)
                    .or_else(|| self.reveal_replaced(&target))
                {
                    self.show_room(index);
                } else {
                    self.open_room_preview(&target, via);
                }
            }
            Ok(crate::manage::Address::User(user_id)) => {
                let room_id = self.room_id();
                self.open_user_info(user_id, room_id, None);
            }
            Err(reason) => self.show_toast(reason),
        }
        true
    }

    fn jump_to_reply(&mut self, index: usize) {
        let Some(message) = self.messages().get(index) else {
            return;
        };
        let Some(event_id) = message.reply_event.clone() else {
            let reason = if message.reply_to.is_some() {
                "Original message is not available"
            } else {
                "That message is not a reply"
            };
            self.show_toast(reason);
            return;
        };
        let Some(room_id) = self.room_id() else {
            return;
        };
        let thread_root = if self.thread_open()
            && global_search::find_target_message(self.messages(), &event_id, self.is_demo(), true)
                .is_some()
        {
            self.thread_key().map(str::to_owned)
        } else {
            None
        };
        self.jump_to_event(room_id, event_id, thread_root);
    }

    /// Leaves a detached `/context` slice and reloads the live timeline for the active room
    /// (or open thread).
    pub(super) fn return_to_live(&mut self) {
        self.cancel_pending_jump();
        let keep_selection = (self.focus == Pane::Timeline)
            .then_some(self.timeline.selected)
            .flatten();
        self.timeline = TimelineState::default();
        self.timeline.selected = keep_selection;
        self.row_cache = None;
        self.timeline_rev += 1;
        self.repaint = true;
        if let Some(root) = self.threads.open_root().map(str::to_owned) {
            self.generation = self.allocate_gen();
            if let Some(room_id) = self.room_id() {
                self.send_matrix(MatrixCmd::OpenThread {
                    room_id,
                    root,
                    generation: self.generation,
                });
            }
        } else {
            self.request_timeline();
        }
    }

    /// Whether the room of the start-up target can be taken as one the account is not
    /// in: at once without a server, else when it stayed missing for a while after the
    /// lists counted as synced (the tick asks again).
    fn startup_room_is_missing(&mut self) -> bool {
        if self.is_demo() {
            return true;
        }
        if self.sync != Some(SyncStatus::Synced) {
            self.startup_missing_since = None;
            return false;
        }
        let since = *self.startup_missing_since.get_or_insert_with(Instant::now);
        since.elapsed() >= self.startup_room_wait
    }

    /// Opens `startup_target` (or `startup_room`) once login/rooms/sync conditions
    /// allow it.
    pub fn maybe_open_startup_target(&mut self) {
        if self.startup_target.is_none() && self.startup_room.is_none() {
            return;
        }
        if !self.is_demo()
            && (self.logged_out
                || self.user_id.is_none()
                || !self.rooms_received
                || self.modal.is_some()
                || self.recovery_due && (self.verify.typing() || !self.something_typed()))
        {
            // The wait for a missing room does not run behind a login or another
            // popup (nor before the recovery key popup that waits for a pause in the
            // typing; one that waits for a draft to be sent would hold it up too long): it
            // starts again when the way is clear.
            self.startup_missing_since = None;
            return;
        }
        if let Some(matches) = &self.startup_room {
            if let Some(index) = self.rooms.iter().position(|room| matches(&room.id)) {
                self.startup_room = None;
                self.show_room(index);
            } else if self.startup_room_is_missing() {
                // Left since, or of an account that was here before: nothing to open.
                self.startup_room = None;
                self.show_toast("The room of that notification is not in your list");
            }
            return;
        }
        let Some(raw) = self.startup_target.as_deref() else {
            return;
        };
        let parsed = crate::manage::parse_address(raw);
        match parsed {
            Err(reason) => {
                self.startup_target = None;
                self.show_toast(reason);
            }
            Ok(crate::manage::Address::Event { room, event, .. }) => {
                if let Some(index) = self
                    .find_joined_room(&room)
                    .or_else(|| self.reveal_replaced(&room))
                {
                    self.startup_target = None;
                    let room_id = self.rooms[index].id.clone();
                    self.jump_to_event(room_id, event, None);
                } else if self.startup_room_is_missing() {
                    self.startup_target = None;
                    self.show_toast("Join this room before jumping to a message in it");
                }
            }
            Ok(crate::manage::Address::Room { target, via }) => {
                if let Some(index) = self
                    .find_joined_room(&target)
                    .or_else(|| self.reveal_replaced(&target))
                {
                    self.startup_target = None;
                    self.show_room(index);
                } else if self.startup_room_is_missing() {
                    self.startup_target = None;
                    self.open_room_preview(&target, via);
                }
            }
            Ok(crate::manage::Address::User(user_id)) => {
                self.startup_target = None;
                self.open_user_info(user_id, None, None);
            }
        }
    }

    /// Whether something of the selected message could not be sent: the message itself
    /// (one of ours), or a change of ours to it (an edit, a deletion, a reaction).
    pub(crate) fn selected_failed(&self) -> bool {
        self.timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .is_some_and(Message::failed_any)
    }

    /// Whether the selected message is a send of ours whose file was lost
    /// ([`Message::send_lost`]): it can be discarded, not tried again.
    pub(crate) fn selected_lost(&self) -> bool {
        self.timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .is_some_and(|message| message.send_lost)
    }

    /// Which change of ours to the selected message could not be sent, if it is on the
    /// server (what Del throws away, see [`Message::failed_change`]). Of what is shown:
    /// the open thread's messages while one is open.
    pub(crate) fn selected_failed_change(&self) -> Option<crate::model::FailedChange> {
        self.timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .filter(|message| message.state == SendState::Sent)
            .and_then(Message::failed_change)
    }

    /// System lines and the "new" marker cannot be selected.
    fn selectable(&self, index: usize) -> bool {
        self.messages()
            .get(index)
            .is_some_and(|m| !matches!(m.kind, MsgKind::System | MsgKind::ReadMarker))
    }

    /// The nearest selectable message from `from` in the given direction, inclusive.
    fn find_selectable(&self, from: usize, forward: bool) -> Option<usize> {
        if forward {
            (from..self.messages().len()).find(|i| self.selectable(*i))
        } else {
            (0..=from.min(self.messages().len().checked_sub(1)?))
                .rev()
                .find(|i| self.selectable(*i))
        }
    }

    pub(crate) fn room_id(&self) -> Option<String> {
        self.room().map(|room| room.id.clone())
    }

    /// Allocates a strictly increasing timeline/jump generation id so late worker
    /// events for a superseded view or cancelled jump are dropped.
    pub(super) fn allocate_gen(&mut self) -> u64 {
        self.next_gen = self.next_gen.max(self.generation).wrapping_add(1).max(1);
        self.next_gen
    }

    /// Asks the worker for the open room's timeline. Every call starts a new
    /// generation, so late updates for an earlier room are recognised and dropped.
    fn request_timeline(&mut self) {
        self.generation = self.allocate_gen();
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::OpenRoom {
                room_id,
                generation: self.generation,
            });
        }
        self.follow_room_emotes();
    }

    /// Called after each draw: loads older messages when the view shows the oldest
    /// loaded one, and newer ones when at the bottom of a detached slice.
    pub fn after_draw(&mut self) {
        // A custom emoji's picture travelled in a cell that was painted over: drawn
        // again, with another copy carrying it (see `ImageStore::verify`).
        if self.images.take_redraw() {
            self.dirty = true;
        }
        self.maybe_mark_read();
        self.maybe_load_older();
        self.maybe_load_newer();
        self.send_image_requests();
        self.send_preview_requests();
        self.identity_watch();
    }

    /// Sends a read receipt, but only for what the user can actually be looking at:
    /// the messages are on screen, at the newest live message, nothing covers them and the
    /// terminal window has the focus. Once per newest message.
    fn maybe_mark_read(&mut self) {
        // No chat is open: nothing is on screen to have been read.
        if self.chat_closed {
            self.timeline.drawn = false;
            return;
        }
        let seen = std::mem::take(&mut self.timeline.drawn)
            && !self.timeline.detached
            && self.timeline.scroll == 0
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && self.window_focused;
        // A thread whose replies have not arrived yet shows nothing to have read.
        if !seen || !self.worker_live() || self.thread_loading() {
            return;
        }
        // Where the "new" line goes is read from the room's first messages after
        // opening it; a receipt sent before that would move what it is read from. And a
        // room the app may still change for another was not chosen to be read.
        if self.unread_line_pending() || self.first_room_may_change() {
            return;
        }
        let newest = self.messages().iter().rev().find_map(|m| match &m.item {
            Some(ItemRef::Event(id)) => Some(id.clone()),
            _ => None,
        });
        let hidden_unread = self.room().is_some_and(|r| {
            !r.is_pending() && !r.marked_unread && (r.unread > 0 || r.bold || r.mention)
        });
        let unread_state = self
            .room()
            .map(|r| (r.id.clone(), r.server_count, r.unread, r.bold, r.mention));
        if newest.is_some() && newest != self.timeline.marked_read {
            self.note_read(newest.as_deref());
            self.timeline.marked_read = newest;
            self.timeline.hidden_read_state = unread_state;
        } else if self.has_pending_unread_mark()
            || (hidden_unread && unread_state != self.timeline.hidden_read_state)
        {
            // The bottom of the room is on screen with no new visible messages, yet the
            // room opened unread, settled at a trailing marker, or the server still counts
            // unread messages (e.g. from ignored senders): send a read receipt to clear them.
            self.note_read(newest.as_deref());
            self.timeline.hidden_read_state = unread_state;
        } else {
            return;
        }
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::MarkRead {
                room_id,
                public: self.read_receipts,
            });
        }
    }

    /// Loads older messages when the oldest loaded one is on screen. A request is only
    /// made to fill a view that is not full yet, or after the user scrolled up; a
    /// finished request alone never triggers the next one once the view is full.
    fn maybe_load_older(&mut self) {
        /// Requests that brought nothing to show (only hidden events) before giving
        /// up on filling the view by ourselves.
        const MAX_EMPTY: u8 = 5;
        let count = self.messages().len();
        let view = &mut self.timeline;
        if !std::mem::take(&mut view.want_older) || view.loading_older || view.reached_start {
            return;
        }
        // A failed page stops it (`auto_fill_failed`) until its pause is over, the sync is
        // back, or a page loads (see `older_retry_tick`).
        let filling = !view.view_full && !view.auto_fill_failed && view.empty_batches < MAX_EMPTY;
        if !(view.older_armed || filling) {
            return;
        }
        if !self.worker_live() || self.room().is_none_or(|r| r.is_pending()) {
            return;
        }
        self.timeline.older_armed = false;
        self.timeline.older_failed = None;
        self.timeline.loading_older = true;
        self.timeline.count_at_request = count;
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::Paginate {
                room_id,
                generation: self.generation,
            });
        }
    }

    /// Loads newer messages when the newest loaded message of a detached `/context` slice
    /// is on screen and either the view is not full yet or the user scrolled downward.
    fn maybe_load_newer(&mut self) {
        let count = self.messages().len();
        let view = &mut self.timeline;
        if !view.detached {
            view.want_newer = false;
            return;
        }
        if !std::mem::take(&mut view.want_newer) || view.loading_newer || view.reached_end {
            return;
        }
        let filling = !view.view_full && view.empty_forward_batches < MAX_EMPTY_FORWARD;
        if !(view.newer_armed || filling) {
            return;
        }
        if !self.worker_live() || self.room().is_none_or(|r| r.is_pending()) {
            return;
        }
        self.timeline.newer_armed = false;
        self.timeline.loading_newer = true;
        self.timeline.forward_count_at_request = count;
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::PaginateForwards {
                room_id,
                generation: self.generation,
            });
        }
    }

    /// The timeline id of the message a pending reply or edit points at, before the list
    /// is replaced.
    fn compose_target_id(&self) -> Option<String> {
        match self.compose_mode {
            ComposeMode::Reply(i) | ComposeMode::Edit(i) => {
                self.messages().get(i).map(|m| m.id.clone())
            }
            ComposeMode::Normal => None,
        }
    }

    /// The stable identity (event or local transaction id) of the message a pending reply
    /// or edit points at, if it has one.
    pub(super) fn compose_target_item(&self) -> Option<ItemRef> {
        match self.compose_mode {
            ComposeMode::Reply(i) | ComposeMode::Edit(i) => {
                self.messages().get(i).and_then(|m| m.item.clone())
            }
            ComposeMode::Normal => None,
        }
    }

    /// Keeps a pending reply or edit on the message with `item` after switching to
    /// another timeline, or cancels it if that message is not shown (or had no identity).
    pub(super) fn remap_compose_mode_by_item(&mut self, item: Option<&ItemRef>) {
        let compose_at = item.and_then(|wanted| {
            self.messages()
                .iter()
                .position(|m| m.item.as_ref() == Some(wanted))
        });
        self.apply_remapped_compose(compose_at);
    }

    fn apply_remapped_compose(&mut self, compose_at: Option<usize>) {
        self.compose_mode = match (self.compose_mode, compose_at) {
            (ComposeMode::Reply(_), Some(i)) => ComposeMode::Reply(i),
            (ComposeMode::Edit(_), Some(i)) => ComposeMode::Edit(i),
            (ComposeMode::Edit(_), None) => {
                // The message being edited is gone; its text must not be sent as new.
                self.end_edit();
                self.show_toast("Edit cancelled: that message is no longer shown");
                ComposeMode::Normal
            }
            (ComposeMode::Reply(_), None) => {
                self.show_toast("Reply cancelled: that message is no longer shown");
                ComposeMode::Normal
            }
            (ComposeMode::Normal, _) => ComposeMode::Normal,
        };
    }

    /// Asks for image packs if any shown message has a custom emoji reaction.
    pub(super) fn request_custom_reaction_emotes(&mut self) {
        let custom_reaction = self.messages().iter().any(|m| {
            m.reactions.iter().any(|r| {
                r.key
                    .get(..6)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mxc://"))
            })
        });
        if custom_reaction {
            self.want_emotes();
        }
    }

    /// Replaces the open conversation's messages with `messages`, keeping the selection
    /// and any pending reply or edit on the same messages. On updates from the same
    /// timeline, messages match by their local timeline id (falling back to `ItemRef` if
    /// rebuilt in place); across a timeline change or reset, they match by `ItemRef`
    /// (covering both server event ids and in-flight transaction ids) so local ids from
    /// another timeline can never collide.
    fn apply_timeline(&mut self, mut messages: Vec<Message>, same_timeline: bool) {
        // The worker told apart who shares a name among the messages; the room's
        // members, where the app holds them, may know of more.
        if let Some(room_id) = self.room_id() {
            self.complete.mark_namesakes(&room_id, &mut messages);
        }
        if let Some(security) = &self.verify.security {
            for message in &mut messages {
                message.say_what_helps(security);
            }
        }
        let selected_id = same_timeline
            .then(|| {
                self.timeline
                    .selected
                    .and_then(|i| self.messages().get(i).map(|m| m.id.clone()))
            })
            .flatten();
        let selected_item = self
            .timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .and_then(|m| m.item.clone());
        let compose_id = same_timeline.then(|| self.compose_target_id()).flatten();
        let compose_item = self.compose_target_item();
        let before = self
            .messages_mut()
            .map(|target| std::mem::replace(target, messages))
            .unwrap_or_default();
        self.places_follow_messages(&before, same_timeline);
        self.request_custom_reaction_emotes();
        let find = |id: Option<&str>, item: Option<&ItemRef>| {
            id.and_then(|id| self.messages().iter().position(|m| m.id == id))
                .or_else(|| {
                    item.and_then(|wanted| {
                        self.messages()
                            .iter()
                            .position(|m| m.item.as_ref() == Some(wanted))
                    })
                })
        };
        let selected_at = find(selected_id.as_deref(), selected_item.as_ref());
        let compose_at = same_timeline.then(|| find(compose_id.as_deref(), compose_item.as_ref()));

        if self.timeline.selected.is_some() {
            self.timeline.selected =
                selected_at.or_else(|| self.find_selectable(usize::MAX, false));
            if self.timeline.selected.is_none() && self.focus == Pane::Timeline {
                self.set_focus(Pane::Composer);
            }
        }
        if let Some(compose_at) = compose_at {
            self.apply_remapped_compose(compose_at);
        } else {
            self.remap_compose_mode_by_item(compose_item.as_ref());
        }
        self.sync_timeline_viewer_on_timeline();
    }

    /// The user's own latest message that can be edited, if the composer is free for
    /// it: empty, and neither answering nor editing. This is what `Action::EditLast`
    /// edits; it has no key unless the user gave it one.
    pub(crate) fn last_editable(&self) -> Option<usize> {
        if !self.composer.is_empty() || self.compose_mode != ComposeMode::Normal {
            return None;
        }
        let last = self.messages().iter().rposition(Message::editable)?;
        // One that could not be sent (or a change to it) wants sending again or
        // discarding first, which is offered on the message itself; an older one is not
        // "the last".
        (!self.messages()[last].failed_any()).then_some(last)
    }

    /// Starts editing the message at `index` with its text in the composer.
    fn edit_message(&mut self, index: usize) {
        let Some(message) = self.messages().get(index) else {
            return;
        };
        if message.poll.is_some() {
            self.open_poll_edit(index);
            return;
        }
        // An action stays an action, and a notice stays a notice, when edited.
        let text = match message.kind {
            MsgKind::Emote => format!("/me {}", message.body),
            MsgKind::Notice => format!("/notice {}", message.body),
            MsgKind::Text
            | MsgKind::System
            | MsgKind::Redacted
            | MsgKind::Undecryptable
            | MsgKind::ReadMarker => message.body.clone(),
        };
        self.begin_edit(index, &text);
    }

    /// Starts editing: the unsent draft is put aside and comes back afterwards.
    fn begin_edit(&mut self, index: usize, text: &str) {
        let marks = self
            .messages()
            .get(index)
            .map(|msg| {
                let marks =
                    crate::complete::marks_from_message(msg.html.as_deref(), msg.mentions.as_ref());
                let had = msg
                    .mentions
                    .as_ref()
                    .is_some_and(|m| !m.user_ids.is_empty() || m.room);
                (marks, had)
            })
            .unwrap_or_default();
        self.edit_in_composer(index, text, marks);
        self.set_focus(Pane::Composer);
    }

    /// Puts `text` into the composer as a change of the message at `index`, with whom it
    /// mentions, and whether that message mentioned somebody.
    fn edit_in_composer(
        &mut self,
        index: usize,
        text: &str,
        (marks, had_mentions): (Vec<crate::complete::MentionMark>, bool),
    ) {
        let already_editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        if !already_editing {
            self.edit_stash = Some(self.composer.take());
        }
        self.stash_marks_for_edit(marks, had_mentions, already_editing);
        self.composer.set_text(text);
        self.compose_mode = ComposeMode::Edit(index);
    }

    /// Ends an edit (sent, cancelled or impossible) and brings the draft back.
    fn end_edit(&mut self) {
        let draft = self.edit_stash.take().unwrap_or_default();
        self.composer.set_text(&draft);
        self.restore_marks_after_edit();
        self.compose_mode = ComposeMode::Normal;
    }

    fn push_message(&mut self, message: Message) {
        if let Some(messages) = self.messages_mut() {
            messages.push(message);
        }
    }

    fn toggle_reaction(&mut self, msg: usize, key: &str) {
        // A custom emoji goes by its address; its name goes along for other clients to
        // show where they do not know the picture. The key itself is sent as it is: an
        // own reaction is taken back by exactly its key.
        let address = key.trim();
        let shortcode = crate::matrix::is_valid_mxc(address)
            .then(|| self.emotes.catalog.shortcode_for_url(address))
            .flatten()
            .map(str::to_owned);
        self.toggle_reaction_named(msg, key, shortcode);
    }

    /// [`App::toggle_reaction`], with the `shortcode` a custom emoji was chosen by: two
    /// packs may name the same picture differently.
    fn toggle_reaction_named(&mut self, msg: usize, key: &str, shortcode: Option<String>) {
        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot react right now");
                return;
            }
            let item = self.messages().get(msg).and_then(|m| m.item.clone());
            if let (Some(item), Some(room_id)) = (item, self.room_id()) {
                self.send_matrix(MatrixCmd::ToggleReaction {
                    room_id,
                    item,
                    key: key.to_owned(),
                    shortcode,
                });
            }
            return;
        }
        let Some(message) = self.messages_mut().and_then(|m| m.get_mut(msg)) else {
            return;
        };
        match message.reactions.iter().position(|r| r.key == key) {
            Some(at) => {
                let reaction = &mut message.reactions[at];
                if reaction.own {
                    reaction.own = false;
                    reaction.count -= 1;
                    if reaction.count == 0 {
                        message.reactions.remove(at);
                    }
                } else {
                    reaction.own = true;
                    reaction.count += 1;
                }
            }
            None => message.reactions.push(Reaction {
                key: key.to_owned(),
                count: 1,
                own: true,
                failed: false,
            }),
        }
    }

    fn delete_message(&mut self, index: usize) {
        // A big file of ours on its way: cancelled, or discarded if it failed.
        if self.drop_big_upload_at(index) {
            return;
        }
        match self.messages().get(index) {
            None => return,
            // A change of ours that could not be sent is discarded, on anyone's message:
            // our reaction, or our deletion as a moderator, sits on someone else's.
            Some(message)
                if message.state == SendState::Sent && message.failed_change().is_some() =>
            {
                let item = message.item.clone();
                if !self.is_demo() {
                    if !self.worker_live() {
                        self.show_toast("Not connected; cannot discard failed change right now");
                        return;
                    }
                    if let (Some(item), Some(room_id)) = (item, self.room_id()) {
                        self.send_matrix(MatrixCmd::Discard { room_id, item });
                    }
                }
                return;
            }
            Some(message) if !message.own => {
                if self.room().is_some_and(|r| r.power.can_redact_other)
                    && message.state == SendState::Sent
                    && message.kind != MsgKind::Redacted
                    && !message.is_system_or_marker()
                {
                    self.open_redact_confirm(index);
                } else {
                    self.show_toast("You can only delete your own messages");
                }
                return;
            }
            Some(_) => {}
        }
        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot delete message right now");
                return;
            }
            // The timeline update that follows shows it as deleted.
            let item = self.messages().get(index).and_then(|m| m.item.clone());
            // One not sent (it failed, or waits in the send queue) is taken out of the
            // queue, and its text comes back as it would be typed again. Not a file's, a
            // picture's, a sticker's or a poll's: what is shown for them (a name, a
            // caption, the poll's question) is no message to write again.
            let back = self
                .messages()
                .get(index)
                .filter(|message| {
                    message.own
                        && message.state != SendState::Sent
                        && message.file.is_none()
                        && message.image.is_none()
                        && message.poll.is_none()
                        && !message.send_lost
                })
                .and_then(|message| crate::format::written_again(message.kind, &message.body));
            if let (Some(item), Some(room_id)) = (item, self.room_id()) {
                // Del again on it before the timeline shows it gone puts nothing back
                // a second time.
                let first = self.drafts.discard_once(&item);
                self.edits.forget(&item);
                self.send_matrix(MatrixCmd::Redact {
                    room_id,
                    item,
                    reason: None,
                });
                if let Some(text) = back.filter(|_| first) {
                    self.put_discarded_back(&text);
                }
            }
            return;
        }
        self.remove_demo_message(index);
    }

    /// Drops the message at `index` from the demo list, keeping the selection and any
    /// pending reply or edit on the remaining messages.
    pub(super) fn remove_demo_message(&mut self, index: usize) {
        if let Some(messages) = self.messages_mut() {
            messages.remove(index);
        }
        self.places_close_gap(index);
        // Keep a pending reply or edit pointing at the right message.
        self.compose_mode = match self.compose_mode {
            ComposeMode::Reply(i) | ComposeMode::Edit(i) if i == index => {
                if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                    self.end_edit();
                }
                ComposeMode::Normal
            }
            ComposeMode::Reply(i) if i > index => ComposeMode::Reply(i - 1),
            ComposeMode::Edit(i) if i > index => ComposeMode::Edit(i - 1),
            other @ (ComposeMode::Normal | ComposeMode::Reply(_) | ComposeMode::Edit(_)) => other,
        };
        if self.messages().is_empty() {
            self.timeline.selected = None;
            self.set_focus(Pane::Composer);
        } else {
            self.timeline.selected = self
                .find_selectable(index, false)
                .or_else(|| self.find_selectable(index, true));
            self.timeline.reveal_selected = true;
            if self.timeline.selected.is_none() {
                self.set_focus(Pane::Composer);
            }
        }
    }

    /// Before the open conversation is left, for another one or for none: an edit is given up,
    /// as it belongs to the messages there, and the unsent text goes to the store while it
    /// still is the open draft. A draft kept aside for a command that has become plain text, or
    /// was deleted, is in the composer again after that, with its marks: else it would be
    /// hidden there at the return. One whose command is still typed stays aside.
    fn settle_draft(&mut self) {
        self.cancel_compose();
        self.reclaim_aside_if_plain();
        self.save_draft();
        if self.composer.text().trim().is_empty() {
            self.restore_aside_draft();
        }
    }

    fn cancel_compose(&mut self) {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            self.end_edit();
        }
        self.compose_mode = ComposeMode::Normal;
    }

    pub(crate) fn perform(&mut self, action: Action) {
        if !action.available_with_voice(self.platform, self.browser_voice_enabled()) {
            return;
        }
        self.dirty = true;
        if action.replaces_find_bar() {
            self.leave_find_bar();
        }
        if !matches!(
            action,
            Action::Quit | Action::Suspend | Action::Open | Action::JumpToReply
        ) {
            self.cancel_pending_jump();
        }
        // What the picture viewer shows (one of the gallery's, say), or the video that
        // plays over the chat, needs no chat.
        let viewer = matches!(action, Action::Save | Action::OpenExternal) && self.viewer_saves();
        if self.chat_closed && action.needs_open_chat() && !viewer {
            // No chat is open, so there is nothing for it to act on. Moving about
            // just does not happen; a command says why nothing did.
            if !matches!(
                action,
                Action::FocusNext
                    | Action::FocusPrev
                    | Action::Focus(_)
                    | Action::FocusDir(_)
                    | Action::PageUp
                    | Action::PageDown
                    | Action::JumpToNewest
                    | Action::JumpToOldest
                    | Action::SelectOlder
                    | Action::SelectNewer
            ) {
                self.show_toast("No chat is open");
            }
            return;
        }
        match action {
            Action::Quit => self.quit_asked(),
            Action::Suspend => {
                // Nothing could stop it while the app is away, and no microphone
                // stays open behind a stopped app.
                self.stop_audio();
                // The programs that transcribe and translate go on: they use neither
                // the terminal nor the sound device and are in process groups of their
                // own, and a long transcription is not thrown away for a look at the
                // shell. Their time limits run on meanwhile and are applied when the
                // app is back; if the app is killed while away, the system kills them.
                self.stop_recording();
                self.suspend_requested = true;
            }
            Action::FocusNext => self.set_focus(match self.focus {
                Pane::Sidebar => Pane::Timeline,
                Pane::Timeline => Pane::Composer,
                Pane::Composer => Pane::Sidebar,
            }),
            Action::FocusPrev => self.set_focus(match self.focus {
                Pane::Sidebar => Pane::Composer,
                Pane::Timeline => Pane::Sidebar,
                Pane::Composer => Pane::Timeline,
            }),
            Action::Focus(pane) => self.set_focus(pane),
            Action::FocusDir(dir) => match (dir, self.focus) {
                (Dir::Left, _) => self.set_focus(Pane::Sidebar),
                (Dir::Right, Pane::Sidebar) => self.set_focus(Pane::Composer),
                (Dir::Right, _) => {}
                (Dir::Up, _) => self.set_focus(Pane::Timeline),
                (Dir::Down, _) => self.set_focus(Pane::Composer),
            },
            Action::FocusRoomFilter => {
                self.set_focus(Pane::Sidebar);
                self.sidebar.filter_active = true;
                self.sidebar.filter_opened = true;
                self.sidebar.filter.clear();
                self.sidebar.cursor = 0;
            }
            Action::ToggleHelp => {
                self.help_open = !self.help_open;
                self.help_lines = crate::scroll::Text::default();
                if self.help_open {
                    self.composer.set_selection(None);
                }
            }
            Action::ToggleSidebar => {
                self.sidebar.hidden = !self.sidebar.hidden;
                self.save_setting("sidebar_hidden", self.sidebar.hidden);
                // The list would fill the window if it kept the focus.
                self.dragging_splitter = false;
                if self.sidebar.hidden && self.focus == Pane::Sidebar {
                    self.set_focus(Pane::Composer);
                }
                // Pictures are placed by column: everything moves.
                self.repaint = true;
            }
            Action::CycleTheme => {
                self.step_theme(1);
            }
            Action::Back => self.back(),
            Action::CloseChat => self.leave_for_room_list(),
            Action::PageUp => {
                // At the oldest message already, it may stand at the most there is until the
                // next draw.
                let step = self.timeline.page.saturating_sub(1).max(1);
                self.timeline.scroll = self.timeline.scroll.saturating_add(step);
                self.timeline.older_armed = true;
            }
            Action::PageDown => {
                let step = self.timeline.page.saturating_sub(1).max(1);
                self.timeline.scroll = self.timeline.scroll.saturating_sub(step);
                self.timeline.newer_armed = true;
            }
            Action::JumpToNewest => {
                if self.timeline.detached {
                    self.return_to_live();
                } else {
                    self.timeline.scroll = 0;
                    if self.focus == Pane::Timeline {
                        self.timeline.selected = self.find_selectable(usize::MAX, false);
                    }
                }
            }
            Action::JumpToOldest => {
                self.timeline.scroll = usize::MAX;
                self.timeline.older_armed = true;
                if self.focus == Pane::Timeline {
                    self.timeline.selected = self.find_selectable(0, true);
                    self.timeline.reveal_selected = true;
                }
            }

            Action::SidebarUp => self.move_sidebar_cursor(-1),
            Action::SidebarDown => self.move_sidebar_cursor(1),
            Action::SidebarTop | Action::SidebarBottom => {
                // From the palette the list may not have the focus: its cursor is
                // drawn only with it, and a narrow window shows the list only then.
                if self.focus != Pane::Sidebar {
                    self.set_focus(Pane::Sidebar);
                }
                let count = self.visible_rooms().len();
                if count > 0 {
                    self.sidebar.cursor = if action == Action::SidebarTop {
                        0
                    } else {
                        count - 1
                    };
                    self.sidebar.reveal_cursor = true;
                }
            }
            Action::SidebarOpen => {
                if let Some(index) = self.cursor_room() {
                    self.open_room(index);
                }
            }

            Action::SelectOlder => match self.timeline.selected {
                Some(i) if self.focus == Pane::Timeline => {
                    match i
                        .checked_sub(1)
                        .and_then(|j| self.find_selectable(j, false))
                    {
                        Some(older) => self.timeline.selected = Some(older),
                        // At the oldest loaded message: ask for more history.
                        None => self.timeline.older_armed = true,
                    }
                    self.timeline.reveal_selected = true;
                }
                _ => {
                    self.set_focus(Pane::Timeline);
                    // Asked for by key: select from the newest and show it, even if
                    // the view was scrolled away.
                    if self.timeline.selected.is_none() {
                        self.timeline.selected = self.find_selectable(usize::MAX, false);
                    }
                    self.timeline.reveal_selected = true;
                }
            },
            Action::SelectNewer => {
                let newer = self
                    .timeline
                    .selected
                    .and_then(|i| self.find_selectable(i + 1, true));
                match newer {
                    Some(newer) => {
                        self.timeline.selected = Some(newer);
                        self.timeline.reveal_selected = true;
                        if self.timeline.detached {
                            self.timeline.newer_armed = true;
                        }
                    }
                    None if self.timeline.detached && !self.timeline.reached_end => {
                        self.timeline.scroll = 0;
                        self.timeline.newer_armed = true;
                    }
                    None => {
                        self.timeline.scroll = 0;
                        self.set_focus(Pane::Composer);
                    }
                }
            }
            Action::Reply
                if !self.is_demo()
                    && self
                        .timeline
                        .selected
                        .and_then(|i| self.messages().get(i))
                        .is_some_and(Message::failed_any) =>
            {
                if !self.worker_live() {
                    self.show_toast("Not connected; cannot resend right now");
                    return;
                }
                // A big file of ours: tried again with the file the page holds.
                if let Some(at) = self.timeline.selected
                    && self.retry_big_upload_at(at)
                {
                    return;
                }
                let selected = self.timeline.selected.and_then(|i| self.messages().get(i));
                // A send whose file was lost: trying again cannot help, and is not asked
                // for. What works is said again.
                if let Some(reason) = selected
                    .filter(|m| m.send_lost)
                    .map(|m| m.send_error.clone().unwrap_or_default())
                {
                    self.show_toast(format!("Not sent: {reason}"));
                } else if let (Some(item), Some(room_id)) =
                    (selected.and_then(|m| m.item.clone()), self.room_id())
                {
                    self.send_matrix(MatrixCmd::Retry { room_id, item });
                }
            }
            Action::Reply => {
                if let Some(i) = self.timeline.selected {
                    if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                        self.end_edit();
                    }
                    self.compose_mode = ComposeMode::Reply(i);
                    self.set_focus(Pane::Composer);
                }
            }
            Action::Edit => {
                if self.recording_refuses_edit() {
                    return;
                }
                let selected = self.timeline.selected;
                match selected.and_then(|i| self.messages().get(i).map(|m| (i, m))) {
                    Some((i, message)) if message.editable() => self.edit_message(i),
                    Some((_, message)) if message.own => {
                        self.show_toast("This message cannot be edited");
                    }
                    Some(_) => self.show_toast("You can only edit your own messages"),
                    None => {}
                }
            }
            Action::EditLast => {
                if self.recording_refuses_edit() {
                    return;
                }
                match self.last_editable() {
                    Some(i) => self.edit_message(i),
                    None if !self.composer.is_empty()
                        || self.compose_mode != ComposeMode::Normal =>
                    {
                        self.show_toast("Finish what you are writing first")
                    }
                    // The last one could not be sent: there it is, to be sent again or
                    // discarded, which is offered on the message itself.
                    None if self
                        .messages()
                        .iter()
                        .rfind(|message| message.editable())
                        .is_some_and(Message::failed_any) =>
                    {
                        self.perform(Action::SelectOlder)
                    }
                    None => self.show_toast("There is no message of yours to edit here"),
                }
            }
            Action::React => {
                if let Some(i) = self.timeline.selected
                    && self.modal.is_none()
                    && let Some(message) = self.messages().get(i)
                {
                    if !crate::menu::can_react(message, !self.is_demo()) {
                        self.show_toast("This message cannot be reacted to");
                        return;
                    }
                    // Warm up custom emoji packs now so morphing into the full picker is instant.
                    self.want_emotes();
                    let Some(target) = self.message_ref(i) else {
                        return;
                    };
                    let anchor = self.message_anchor(i);
                    let slots = self.quick_reactions();
                    if self.screen.width > 0
                        && self.screen.height > 0
                        && crate::menu::Menu::place_quick_react(
                            self.screen,
                            slots.len(),
                            anchor,
                            None,
                        )
                        .is_none()
                    {
                        self.open_emoji_picker_for_message(i, None);
                    } else {
                        self.open_modal(Modal::QuickReact(crate::modal::QuickReactPopup::new(
                            target, slots, anchor,
                        )));
                    }
                }
            }
            Action::Delete => {
                if let Some(i) = self.timeline.selected {
                    self.delete_message(i);
                }
            }
            // The reason popup, for one's own message too (Del deletes it at once).
            Action::DeleteWithReason => {
                if let Some(i) = self.timeline.selected {
                    self.open_redact_confirm(i);
                }
            }
            Action::Copy => {
                let text = self
                    .timeline
                    .selected
                    .and_then(|i| self.messages().get(i))
                    .map(|message| message.body.clone())
                    .filter(|body| !body.is_empty());
                if let Some(text) = text {
                    self.pending_copy = Some(text.into());
                    self.show_toast("Copied");
                } else {
                    self.show_toast("Nothing to copy");
                }
            }
            Action::CopyCode => self.copy_code_of_selected(),
            Action::OpenExternal => {
                self.cancel_pending_jump();
                if !self.save_attachment_for(true, Action::OpenExternal) {
                    self.show_toast("Nothing here to open in another program");
                }
            }
            Action::ComposeInEditor => self.request_editor(),
            Action::Open => {
                self.cancel_pending_jump();
                let opened = match self.timeline.selected {
                    Some(i) => {
                        // A file or playable media message is about its file, even with
                        // a video thumbnail or a link in the caption.
                        let has_file = self.messages().get(i).is_some_and(|m| m.file.is_some());
                        let votable = self.messages().get(i).is_some_and(|m| {
                            m.poll.is_some()
                                && m.kind != MsgKind::Redacted
                                && m.state == SendState::Sent
                        });
                        let is_video = self.messages().get(i).is_some_and(Message::is_video);
                        if votable {
                            // Opening a poll is voting in it.
                            self.open_poll_vote(i);
                            true
                        } else if self.platform.is_browser() && is_video {
                            self.open_video(i)
                        } else if has_file {
                            self.save_attachment(true)
                        } else {
                            self.play_image(i) || self.open_image(i) || self.open_link(i, 0)
                        }
                    }
                    None => false,
                };
                if !opened {
                    self.show_toast("Nothing to open in this message");
                }
            }
            Action::JumpToReply => {
                if let Some(i) = self.timeline.selected {
                    self.jump_to_reply(i);
                }
            }

            Action::Send => self.send(),
            Action::Newline => self.insert_composer_text("\n"),
            Action::CancelCompose => self.cancel_compose(),

            Action::AcceptInvite => {
                let invited = self.room().filter(|room| room.kind == RoomKind::Invite);
                if let Some(room_id) = invited.map(|room| room.id.clone()) {
                    if !self.is_demo() && !self.worker_live() {
                        self.show_toast("Not connected; try again once reconnected");
                        return;
                    }
                    self.send_matrix(MatrixCmd::Join { room_id });
                }
            }
            Action::DeclineInvite => self.ask_to_give_up(RoomKind::Invite),
            Action::WithdrawKnock => self.ask_to_give_up(RoomKind::Knock),
            Action::OpenEmoji => {
                if self.modal.is_none() {
                    self.set_focus(Pane::Composer);
                    self.want_emotes();
                    let picker = EmojiPicker::open(
                        None,
                        self.recent_emoji.entries(),
                        &self.emotes.catalog,
                        self.skin_tone,
                    );
                    self.open_modal(Modal::Emoji(picker));
                }
            }
            Action::LoginSubmit => self.submit_login(false),
            Action::LoginBrowser => self.submit_login(true),
            Action::LoginQr => self.start_qr_login(),
            Action::LoginLogout => self.logout_from_login(),
            Action::LoginRetry => self.retry_restore(),
            Action::RecoverySubmit => self.submit_recovery(),
            Action::CloseModal => self.close_modal(),
            Action::OpenSettings => {
                if self.modal.is_none() {
                    let paired = self.has_theme_pair();
                    self.open_modal(Modal::Settings(SettingsMenu::for_platform(
                        paired,
                        self.platform,
                    )));
                }
            }
            Action::Search => self.open_search(),
            Action::SearchEverywhere => self.open_global_search(),
            Action::SpaceNext => self.step_space(1),
            Action::SpacePrev => self.step_space(-1),
            Action::FilterUnread => self.toggle_sidebar_filter(true),
            Action::FilterPeople => self.toggle_sidebar_filter(false),
            Action::RoomPrev => self.step_room(-1),
            Action::RoomNext => self.step_room(1),
            Action::RoomActive => self.open_active_room(),
            Action::LastRoom => self.open_last_room(),
            Action::JumpToDate => self.begin_date_jump(),
            Action::SendNotice => self.begin_notice(),
            Action::Save => {
                if !self.save_attachment(false) {
                    self.show_toast("Nothing to save in this message");
                }
            }
            Action::PlayAudio => self.play_audio(),
            Action::Transcribe => self.toggle_note(crate::notes::NoteKind::Transcript),
            Action::TranscribeAgain => self.redo_note(crate::notes::NoteKind::Transcript),
            Action::TranslateAgain => self.redo_note(crate::notes::NoteKind::Translation),
            Action::Translate => self.toggle_note(crate::notes::NoteKind::Translation),
            Action::PauseAudio => self.control_audio(crate::audio::Control::TogglePause),
            Action::SeekAudio(dir) => {
                let seconds = match dir {
                    Dir::Left => -crate::audio::SEEK_SECONDS,
                    Dir::Right => crate::audio::SEEK_SECONDS,
                    Dir::Up | Dir::Down => return,
                };
                self.control_audio(crate::audio::Control::Seek(seconds));
            }
            Action::PlaybackSpeed => self.step_audio_speed(1),
            Action::StartVerification => self.start_verification(),
            Action::Verify(button) => self.verify_button(button),
            Action::OpenThread => {
                if let Some(i) = self.timeline.selected {
                    self.open_thread(i);
                }
            }
            Action::CloseThread => self.close_thread(),
            Action::Attach => {
                if self.modal.is_none() {
                    self.begin_attach();
                }
            }
            Action::RecordVoice => {
                if self.audio.take.is_some() {
                    self.stop_recording();
                } else if self.modal.is_none()
                    && !self.help_open
                    && !self.images.viewer_open()
                    && !self.video_open()
                {
                    self.record_voice();
                }
            }
            Action::PlayVoiceNote => {
                if self.modal.is_none() {
                    self.play_voice_note();
                }
            }
            Action::PastePicture => {
                if self.modal.is_none() {
                    self.request_paste_picture();
                }
            }
            Action::OpenPalette => self.open_palette(),
            Action::OpenRoom(index) => self.open_room(index),
            Action::SelectTheme(index) => {
                if let Some(name) = self.theme_names.get(index).cloned() {
                    self.apply_theme(name.clone());
                    self.show_toast(format!("Theme: {name}"));
                }
            }
            Action::Setting(setting) => self.perform_setting(setting),
            Action::ContextMenu => self.open_menu_by_key(),
            Action::JumpToUnread => self.jump_to_unread(),
            Action::ToggleUnread => self.toggle_unread(),
            Action::MarkAllRead => self.mark_all_read(),
            Action::PinMessage => self.toggle_pin_message(None),
            Action::OpenPinned => self.open_pinned(),
            Action::SaveForLater => self.toggle_saved(),
            Action::RemindMe => self.open_reminder_for_selected(),
            Action::OpenSaved => self.open_saved_list(),
            Action::OpenThreads => self.open_threads(),
            Action::OpenGallery => self.open_gallery(),
            Action::ForwardMessage => self.open_forward_picker(None),
            Action::RetryDecryption => self.retry_decryption(),
            Action::Devices(click) => match (&self.modal, click) {
                (Some(Modal::Sessions(_) | Modal::Keys(_)), _) => self.devices_click(click),
                // The page of a login by a code has the same controls.
                (Some(Modal::Login(_)), _) => self.qr_login_click(click),
                (_, crate::devices::Click::Export) => self.open_key_export(),
                (_, crate::devices::Click::Import) => self.open_key_import(),
                (_, crate::devices::Click::AddDevice) => self.open_add_device(),
                (
                    _,
                    crate::devices::Click::SetUpRecovery
                    | crate::devices::Click::ResetRecoveryKey
                    | crate::devices::Click::RecoveryKey
                    | crate::devices::Click::Catch,
                ) => self.open_recovery_at(click),
                _ => {}
            },
            Action::UserInfo => self.open_user_info_from_selection(),
            Action::MessageDetails => self.open_message_details(),
            Action::Doctor => self.open_doctor(),
            Action::ShowCrashNote => self.open_crash_note(),
            Action::ReadNotice => self.read_notice(),
            Action::RestartWorker => self.request_worker_restart(),
            Action::ApplyUpdate => self.apply_update(),
            Action::OpenCall => self.open_call(),
            Action::GoToNewRoom => self.go_to_new_room(),
            Action::GoToOldRoom => self.go_to_old_room(),
            Action::DeclineCall => self.decline_call(),
            Action::IdentityChanges => self.open_identities(),
            Action::AcceptIdentity => self.resolve_banner_identity(Warning::Changed),
            Action::WithdrawVerification => self.resolve_banner_identity(Warning::VerifiedChanged),
            Action::Identity(click) => self.identity_click(click),
            Action::ArchiveRoom => self.open_archive(),
            Action::CatchUp => self.open_catch_up(),
            Action::CreatePoll => self.open_poll_create(""),
            Action::OpenStickers => {
                self.open_stickers("");
            }
            Action::NewRoom
            | Action::RoomInfo
            | Action::SpaceInfo
            | Action::LeaveRoom
            | Action::InviteUser
            | Action::Manage(_) => self.perform_manage(action),
        }
        self.prune_pending_pastes();
    }

    // ----- popups --------------------------------------------------------------------

    /// Only one popup is shown at a time; the help overlay makes way too.
    fn open_modal(&mut self, modal: Modal) {
        // The recovery key that is shown stays until the user says it is saved.
        if self.recovery_key_shown() {
            self.show_toast(recovery::SAVE_FIRST);
            return;
        }
        // Nor does another window take the place of a message that was begun. (Of the login
        // form's session it is kept: `keep_begun_chat`.)
        if self.message_written() && !matches!(modal, Modal::Login(_)) {
            self.show_toast(begun::CHAT_BEGUN);
            return;
        }
        if matches!(modal, Modal::Recovery(_)) {
            // However it opened: the popup that waited for a pause in the typing is
            // this one.
            self.recovery_due = false;
        } else {
            self.cancel_pending_jump();
        }
        self.composer.set_selection(None);
        self.help_open = false;
        self.bump_modal_gen();
        self.fs_queries.clear_modal();
        let has_logout = matches!(modal, Modal::Settings(_));
        self.modal = Some(modal);
        self.prune_pending_pastes();
        if has_logout {
            // Before the user is there: the answer takes a moment.
            self.ask_queued_anew();
        }
    }

    /// The window that is open from here on is another one, or none: what was asked in the one
    /// before, or is looked up for it, has nothing to do with it.
    pub(super) fn bump_modal_gen(&mut self) {
        self.modal_gen = self.modal_gen.wrapping_add(1);
    }

    fn send_matrix(&self, command: MatrixCmd) {
        if let Some(matrix) = &self.matrix {
            matrix.send(self.in_thread(command));
        }
    }

    /// The login screen is up: a login may be under way, also one Esc was just pressed
    /// for. At the end, the shell gives the worker longer: one that is being saved is
    /// finished first (`matrix::saving`).
    pub fn login_open(&self) -> bool {
        matches!(self.modal, Some(Modal::Login(_)))
    }

    fn submit_login(&mut self, browser: bool) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() {
            return;
        }
        if browser && !form.allows_browser() {
            return;
        }
        if !browser && !form.allows_password() {
            return;
        }
        if !connected {
            return self.refuse(offline_reason);
        }
        form.clear_error();
        form.browser_url = None;
        // In the browser the page itself goes to the account service.
        let waiting = if self.platform.is_browser() {
            "Going to the login page…"
        } else {
            "Waiting for your browser…"
        };
        let command = if form.is_reauth() {
            if browser {
                form.busy = Some(waiting.to_owned());
                MatrixCmd::ReauthBrowser
            } else {
                form.busy = Some("Re-authenticating…".to_owned());
                MatrixCmd::ReauthPassword {
                    password: form.password.take_secret(),
                }
            }
        } else if browser {
            form.busy = Some(waiting.to_owned());
            MatrixCmd::LoginBrowser {
                homeserver: form.homeserver.as_str().to_owned(),
            }
        } else {
            form.busy = Some("Logging in…".to_owned());
            MatrixCmd::LoginPassword {
                homeserver: form.homeserver.as_str().to_owned(),
                username: form.username.as_str().to_owned(),
                password: form.password.take_secret(),
            }
        };
        self.send_matrix(command);
    }

    /// Whether the open window is the form to log in to a session again, and nothing is under
    /// way there: that one has a "Log out".
    fn login_has_logout(&self) -> bool {
        matches!(&self.modal, Some(Modal::Login(form)) if form.is_reauth() && form.busy.is_none())
    }

    /// That form asks whether to log out, and says what is lost, though the button was not
    /// pressed. Not where that could not be done.
    fn login_asks_to_log_out(&mut self) {
        if self.login_has_logout()
            && self.worker_live()
            && let Some(here) = self.here()
        {
            self.asking.ask(About::LogoutAtLogin, here, By::Press);
            self.asking.stays = true;
        }
    }

    /// Esc on the login form: it asks whether to log out, or that is taken back. The focus
    /// stays: confirming is an act of its own (Tab to "Log out" and Enter, or a tap on it),
    /// never Enter right after Esc.
    fn login_escaped(&mut self) {
        if self.question().is_some() {
            self.asking.withdraw();
        } else if self.login_has_logout() && !self.worker_live() {
            self.refuse(self.offline_or_demo_reason());
        } else {
            self.login_asks_to_log_out();
        }
    }

    /// Moves the focus of the login form: it asks whether to log out once the focus is on
    /// "Log out".
    fn move_login_focus(&mut self, moves: impl FnOnce(&mut LoginForm)) {
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() {
            return;
        }
        let before = form.focus;
        moves(form);
        if form.focus != before && form.focus == LoginForm::LOGOUT_BUTTON {
            self.login_asks_to_log_out();
        }
    }

    /// "Log out" on the form to log in to a session again (Enter on it, a tap or a click),
    /// which asks first. The session goes, here only: its token no longer works, so the
    /// server cannot be told.
    fn logout_from_login(&mut self) {
        if !self.login_has_logout() {
            return;
        }
        if !self.worker_live() {
            return self.refuse(self.offline_or_demo_reason());
        }
        let pressed = self.pressed(About::LogoutAtLogin);
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        match pressed {
            Pressed::Yes => {}
            Pressed::Asks => return form.focus_slot(LoginForm::LOGOUT_BUTTON),
            Pressed::Waits => return,
        }
        form.clear_error();
        form.busy = Some("Logging out…".to_owned());
        self.send_matrix(MatrixCmd::Logout);
        // At once: a quit before the worker is done must not leave them.
        self.forget_what_the_account_kept();
    }

    /// "Try again" after a start that could not open the saved session: the worker
    /// restores it again (and says again what is in the way, if something still is).
    fn retry_restore(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() || !form.can_try_again() {
            return;
        }
        if !connected {
            return self.refuse(offline_reason);
        }
        form.clear_error();
        form.busy = Some(LoginForm::TRYING_AGAIN.to_owned());
        self.send_matrix(MatrixCmd::RetryRestore);
    }

    fn submit_recovery(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Recovery(form)) = &mut self.modal else {
            return;
        };
        // Not in the first moment of a popup that opened by itself.
        if form.busy || !form.armed() || form.key.trim().is_empty() {
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            return;
        }
        form.busy = true;
        form.error = None;
        // Not kept in the form once it is on its way.
        let key = form.key.take_secret();
        self.devices.key_at_work = true;
        self.send_matrix(MatrixCmd::Recover { key });
    }

    /// Single step-back/close path for popups, shared by `Esc`, a tap on the footer's
    /// `Esc` part (`HitId::PopupEscape`), and a backdrop tap (except where a stray tap is
    /// ignored). Steps back one level where a popup has a sub-state (e.g. Settings value
    /// editing, Keybinds capture/conflict, room-info/user-info sub-views, details source),
    /// and closes the popup otherwise. The login screen cannot be dismissed: it cancels a
    /// running login, and an idle re-authenticate form offers to log out instead (or takes
    /// the offer back).
    fn close_modal(&mut self) {
        let had_modal = self.modal.is_some();
        match &mut self.modal {
            // Opening the saved session again cannot be stopped (the worker is not
            // waiting for a login then): what comes of it replaces the form. Nor can a
            // login that is being saved.
            Some(Modal::Login(form)) if form.cannot_stop() => {}
            Some(Modal::Login(form)) if form.code.is_some() => {
                self.qr_login_click(crate::devices::Click::Cancel);
            }
            Some(Modal::Login(form)) => {
                if form.busy.take().is_some() {
                    form.browser_url = None;
                    self.send_matrix(MatrixCmd::CancelLogin);
                } else {
                    self.login_escaped();
                }
            }
            // The key was meant for the window before it.
            Some(Modal::Toast(popup)) if popup.just_opened() => {}
            Some(Modal::Recovery(form)) => {
                // Closed while the key is at work, that goes on, and its end is told.
                let under_way = form.busy;
                self.modal = None;
                self.show_toast(if under_way {
                    "Still unlocking your encrypted history: you will be told how it went"
                } else {
                    "Encrypted history stays locked until you enter the key"
                });
                self.maybe_open_startup_target();
            }
            Some(Modal::Settings(menu)) if menu.editing.is_some() => {
                menu.editing = None;
            }
            Some(Modal::Keybinds(editor))
                if !matches!(editor.stage, crate::keymap::EditorStage::Browse) =>
            {
                editor.stage = crate::keymap::EditorStage::Browse;
                editor.feedback = None;
            }
            Some(
                Modal::Emoji(_)
                | Modal::QuickReact(_)
                | Modal::Settings(_)
                | Modal::Keybinds(_)
                | Modal::IgnoredUsers(_)
                | Modal::Report(_)
                | Modal::Pinned(_)
                | Modal::ReasonConfirm(_)
                | Modal::PollForm(_)
                | Modal::PollVote(_)
                | Modal::Stickers(_)
                | Modal::Threads(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Toast(_),
            ) => {
                self.modal = None;
            }
            Some(Modal::Collect(_)) => self.close_collect(),
            Some(Modal::Gallery(_)) => self.close_gallery(),
            Some(Modal::Palette(_)) => self.close_palette(),
            Some(Modal::Search(_)) => self.close_search(),
            Some(Modal::GlobalSearch(_)) => self.close_global_search(),
            Some(Modal::Verify(_)) => self.verify_escape(),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => self.manage_escape(),
            Some(Modal::UserInfo(_)) => self.escape_user_info(),
            Some(Modal::OwnProfile(_)) => self.escape_own_profile(),
            Some(Modal::Details(_)) => self.escape_details(),
            Some(Modal::Menu(_)) => self.modal = None,
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                self.devices_click(crate::devices::Click::Cancel);
            }
            Some(Modal::Keywords(_)) => self.keywords_escape(),
            Some(Modal::Saved(_)) => self.saved_escape(),
            None => {}
        }
        if had_modal && self.modal.is_none() {
            self.bump_modal_gen();
            self.fs_queries.clear_modal();
        }
        self.prune_pending_pastes();
    }

    /// Opens the full emoji picker directly for message `index` (used by context menu
    /// `"React…"` and when morphing out of `Modal::QuickReact`).
    pub(super) fn open_emoji_picker_for_message(&mut self, index: usize, seed_query: Option<char>) {
        let Some(message) = self.messages().get(index) else {
            return;
        };
        let message_id = message.id.clone();
        self.want_emotes();
        let mut picker = EmojiPicker::open(
            Some((index, message_id)),
            self.recent_emoji.entries(),
            &self.emotes.catalog,
            self.skin_tone,
        );
        if let Some(ch) = seed_query {
            picker.query.set(ch.to_string());
            picker.refilter();
        }
        self.open_modal(Modal::Emoji(picker));
    }

    /// Records a chosen Unicode emoji in `recent_emoji` and persists it when stored.
    fn record_recent_unicode(&mut self, glyph: &str) {
        if self.recent_emoji.owner().is_none()
            && let Some(uid) = &self.user_id
        {
            self.recent_emoji.set_owner(uid.as_str());
        }
        self.recent_emoji.record_unicode(glyph);
        if self.bookmarks.stored {
            self.recent_emoji.save(self.storage.as_ref());
        }
    }

    /// Result `at` of the picker was chosen: react with it (always closes), or put it in
    /// the draft (stays open during compose bursts when `keep_open` is `true`).
    fn pick_emoji(&mut self, at: usize, keep_open: bool) {
        let Some(Modal::Emoji(picker)) = &self.modal else {
            return;
        };
        let Some(pick) = picker.results.get(at).copied() else {
            return;
        };
        let custom = picker.custom_at(at).cloned();
        let is_react = picker.react_to.is_some();
        let staying_open = !is_react && keep_open;
        let react_to = if staying_open {
            if let Some(Modal::Emoji(picker)) = &mut self.modal {
                picker.note_pick(at);
            }
            None
        } else {
            let Some(Modal::Emoji(picker)) = self.modal.take() else {
                return;
            };
            picker.react_to
        };
        if self.recent_emoji.owner().is_none()
            && let Some(uid) = &self.user_id
        {
            self.recent_emoji.set_owner(uid.as_str());
        }
        match (pick, custom.as_ref()) {
            (Pick::Unicode(emoji), _) => {
                self.recent_emoji.record_unicode(emoji.as_str());
                if self.bookmarks.stored {
                    self.recent_emoji.save(self.storage.as_ref());
                }
            }
            (Pick::Custom(_), Some(custom)) => {
                self.recent_emoji
                    .record_custom(&custom.shortcode, &custom.url);
                if self.bookmarks.stored {
                    self.recent_emoji.save(self.storage.as_ref());
                }
            }
            (Pick::Custom(_), None) => {}
        }
        let Some((index, id)) = react_to else {
            self.set_focus(Pane::Composer);
            match (pick, custom) {
                (Pick::Custom(_), Some(custom)) => self.insert_custom_emoji(&custom),
                (Pick::Unicode(emoji), _) => self.insert_composer_text(emoji.as_str()),
                (Pick::Custom(_), None) => {}
            }
            return;
        };
        // A custom emoji reacts by its address, with the name it was chosen by (see
        // `toggle_reaction`).
        let (key, shortcode) = match (pick, custom) {
            (Pick::Custom(_), Some(custom)) => (custom.url, Some(custom.shortcode)),
            (Pick::Unicode(emoji), _) => (emoji.as_str().to_owned(), None),
            (Pick::Custom(_), None) => return,
        };
        // The message may have moved while the picker was open.
        let index = if id.is_empty() {
            Some(index)
        } else {
            self.messages().iter().position(|m| m.id == id)
        };
        if let Some(index) = index {
            self.toggle_reaction_named(index, &key, shortcode);
        }
    }

    /// Puts a custom emoji into the draft as an accepted `:` completion would, so that
    /// it is sent as its picture. It is set apart from a word before it: a shortcode
    /// in the middle of a word stays text.
    fn insert_custom_emoji(&mut self, emoji: &crate::matrix::CustomEmoji) {
        self.delete_selected();
        let cursor = self.composer.cursor();
        let after_word = self.composer.text()[..cursor]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace());
        if after_word {
            self.insert_composer_text(" ");
        }
        let at = self.composer.cursor();
        let target = crate::complete::Target::CustomEmoji {
            shortcode: emoji.shortcode.clone(),
            url: emoji.url.clone(),
        };
        let (text, mark) = crate::complete::replacement(self.composer.text(), &(at..at), &target);
        self.composer.replace_range(at..at, &text);
        self.adjust_marks_for_splice(at, at, self.composer.cursor());
        self.complete.marks.extend(mark);
        self.sync_completion();
    }

    fn on_modal_key(&mut self, key: KeyEvent, code: KeyCode, mods: KeyModifiers) {
        // Esc goes through the single `close_modal()` path for every popup (capturing
        // in Keybinds bypasses `on_modal_key` via `on_key`, and calls `close_modal()`
        // on plain Esc itself).
        if code == KeyCode::Esc {
            self.close_modal();
            return;
        }
        if self.closes_again(key) {
            self.close_again();
            return;
        }
        if let Some(to) = self.list_move(key) {
            self.move_in_list(to);
            return;
        }
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match self.modal.as_mut() {
            Some(Modal::Login(form)) if form.code.is_some() => self.on_qr_login_key(code, mods),
            Some(Modal::Login(form)) => {
                if form.busy.is_some() {
                    return;
                }
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab | KeyCode::Down => self.move_login_focus(LoginForm::next),
                    KeyCode::BackTab | KeyCode::Up => self.move_login_focus(LoginForm::previous),
                    KeyCode::Enter => match form.focus {
                        LoginForm::TRY_AGAIN_BUTTON => self.retry_restore(),
                        LoginForm::BROWSER_BUTTON => self.submit_login(true),
                        LoginForm::PASSWORD_BUTTON => self.submit_login(false),
                        LoginForm::CODE_BUTTON => self.start_qr_login(),
                        LoginForm::LOGOUT_BUTTON => self.logout_from_login(),
                        focus if !form.is_reauth() && focus + 1 < LoginForm::FIELDS => form.next(),
                        _ => {
                            let browser = !form.allows_password();
                            self.submit_login(browser);
                        }
                    },
                    _ => {
                        if let Some(field) = form.field_mut()
                            && field.handle_key(code, mods, EditKeys::FULL).changed()
                        {
                            form.clear_attempt_error();
                        }
                    }
                }
            }
            Some(Modal::Recovery(form)) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    _ if form.busy => {}
                    KeyCode::Enter => self.submit_recovery(),
                    _ => {
                        form.key.handle_key(code, mods, EditKeys::FULL);
                    }
                }
            }
            Some(Modal::Emoji(picker)) => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter => {
                        let keep_open = mods.contains(KeyModifiers::SHIFT);
                        let selected = picker.selected;
                        self.pick_emoji(selected, keep_open);
                    }
                    KeyCode::Tab if plain => self.toggle_selected_emoji_pack_global(),
                    KeyCode::Left if mods == KeyModifiers::ALT || mods == KeyModifiers::SHIFT => {
                        picker.step_category(-1);
                    }
                    KeyCode::Right if mods == KeyModifiers::ALT || mods == KeyModifiers::SHIFT => {
                        picker.step_category(1);
                    }
                    KeyCode::Left if plain => picker.step(-1),
                    KeyCode::Right if plain => picker.step(1),
                    _ => {
                        // Plain Left/Right step the emoji grid; word motion and
                        // line-edit shortcuts still edit the search query.
                        let keys = EditKeys {
                            arrows: false,
                            ..EditKeys::FULL
                        };
                        if picker.query.handle_key(code, mods, keys).changed() {
                            picker.refilter();
                        }
                    }
                }
            }
            Some(Modal::QuickReact(_)) => self.on_quick_react_key(code, mods),
            Some(Modal::Settings(menu)) if menu.editing.is_some() =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter => {
                        let text = menu.editing.take().unwrap_or_default();
                        if let SettingKind::Text(setting) = menu.current().kind() {
                            self.set_setting_text(setting, &text);
                        }
                    }
                    _ => {
                        if let Some(text) = &mut menu.editing {
                            text.handle_key(code, mods, EditKeys::FULL);
                        }
                    }
                }
            }
            Some(Modal::Settings(menu)) => {
                let setting = menu.current();
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ')
                        if !menu.selected_visible =>
                    {
                        menu.reveal = true;
                    }
                    KeyCode::Left => {
                        menu.reveal = true;
                        self.change_setting(setting, -1);
                    }
                    KeyCode::Right => {
                        menu.reveal = true;
                        self.change_setting(setting, 1);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        menu.reveal = true;
                        self.change_setting(setting, 0);
                    }
                    _ => {}
                }
            }
            Some(Modal::Verify(_)) => self.on_verify_key(code, mods),
            Some(Modal::Palette(_)) => self.on_palette_key(code, mods),
            Some(Modal::Search(_)) => self.on_search_key(code, mods),
            Some(Modal::GlobalSearch(_)) => self.on_global_search_key(code, mods),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => self.on_manage_key(code, mods),
            Some(Modal::Menu(_)) => self.on_menu_key(code, mods),
            Some(Modal::Keybinds(_)) => self.on_keybinds_key(key, code, mods),
            Some(Modal::IgnoredUsers(_)) => self.on_ignored_users_key(code, mods),
            Some(Modal::Report(_)) => self.on_report_key(code, mods),
            Some(Modal::Pinned(_)) => self.on_pinned_key(code, mods),
            Some(Modal::ReasonConfirm(_)) => self.on_reason_confirm_key(code, mods),
            Some(Modal::Sessions(_)) => self.on_sessions_key(code, mods),
            Some(Modal::Keys(_)) => self.on_keys_key(code, mods),
            Some(Modal::UserInfo(_)) => self.on_user_info_key(code, mods),
            Some(Modal::OwnProfile(_)) => self.on_own_profile_key(code, mods),
            Some(Modal::PollForm(_)) => self.on_poll_form_key(code, mods),
            Some(Modal::PollVote(_)) => self.on_poll_vote_key(code, mods),
            Some(Modal::Stickers(_)) => self.on_stickers_key(code, mods),
            Some(Modal::Details(_)) => self.on_details_key(code, mods),
            Some(Modal::Threads(_)) => self.on_threads_key(code, mods),
            Some(Modal::Keywords(_)) => self.on_keywords_key(code, mods),
            Some(Modal::Identities(_)) => self.on_identities_key(key.kind, code, mods),
            Some(Modal::Saved(_)) => self.on_saved_key(code, mods),
            Some(Modal::Doctor(_)) => self.on_doctor_key(code, mods),
            Some(Modal::CrashNote(_)) => self.on_crash_note_key(code, mods),
            Some(Modal::Collect(_)) => self.on_collect_key(code, mods),
            Some(Modal::Gallery(_)) => self.on_gallery_key(code, mods),
            Some(Modal::Toast(popup)) => match (code, mods) {
                (KeyCode::Enter, KeyModifiers::NONE) => self.close_modal(),
                // One that opened by itself can come between two words: what is typed
                // neither closes nor scrolls it.
                (KeyCode::Char(_), _) if popup.is_unasked() => {}
                (KeyCode::Char(' ' | 'q'), KeyModifiers::NONE) => self.close_modal(),
                _ => {
                    popup.lines.key(code, mods);
                }
            },
            None => {}
        }
    }

    // ----- Matrix events -------------------------------------------------------------

    pub fn on_matrix(&mut self, event: MatrixEvent) {
        let clicked = matches!(event, MatrixEvent::NoticeClicked { .. });
        self.by_itself(|app| {
            app.on_matrix_event(event);
            // A room the answer opened (a join, an upgrade, a link) may have been opened
            // from a replaced room kept in the list only while it was open.
            app.hide_left_replaced();
        });
        if clicked {
            self.done_by_user(typed::Input::Click);
        }
    }

    /// What is heard between the end of a session and the next [`MatrixEvent::LoggedIn`].
    /// The rest is of the session that has ended, whose last words come late: none of it is
    /// kept for the next account or shown over the login form.
    fn heard_while_logged_out(event: &MatrixEvent) -> bool {
        matches!(
            event,
            // The login screen, and the login that comes.
            MatrixEvent::NeedLogin { .. }
                | MatrixEvent::NeedReauth { .. }
                | MatrixEvent::Blocked { .. }
                | MatrixEvent::BrowserLoginUrl(_)
                | MatrixEvent::BrowserLoginBack { .. }
                | MatrixEvent::LoginQr { .. }
                | MatrixEvent::LoginFailed(_)
                | MatrixEvent::LoginTooLateToStop
                | MatrixEvent::NewLogin
                | MatrixEvent::LoggedIn { .. }
                // The new session's tokens can be refreshed before it says `LoggedIn`.
                | MatrixEvent::SessionSaved(_)
                // The logout is done; what one from the form for a login again deletes.
                | MatrixEvent::LoggedOut
                | MatrixEvent::EarlierStores(_)
                // What the store of the login that comes has.
                | MatrixEvent::DraftsCameBack { .. }
                | MatrixEvent::Queued { request: None, .. }
                // The worker's own state. (`Error`: a login went well, and its session does
                // not start.)
                | MatrixEvent::SessionRestarting
                | MatrixEvent::Error(_)
                | MatrixEvent::WorkerCrashing
                | MatrixEvent::WorkerCrashed
                | MatrixEvent::WorkerNeedsRestart
                // The file of drafts need not hold this one any more, nor the app that one.
                | MatrixEvent::DraftSaved { .. }
                | MatrixEvent::DraftsKept { .. }
                // An archive that was written is a room in plain text: the user is told
                // where it is, whatever became of the session (`on_archived`).
                | MatrixEvent::Collect(crate::matrix::CollectEvent::Archived { .. })
        )
    }

    fn on_matrix_event(&mut self, event: MatrixEvent) {
        if self.logged_out && !Self::heard_while_logged_out(&event) {
            return;
        }
        self.dirty = true;
        if crate::shell::held_events::HeldEvents::is_session_boundary(&event) {
            self.hear_all_late_drafts();
        }
        match event {
            MatrixEvent::NeedLogin { reason } => {
                self.composer.set_selection(None);
                let untold = self.qr_login_to_tell();
                let last = self.stash_for_session_reset(false);
                self.tell_last_drafts(last);
                self.offline_drafts.a_new_store_comes();
                self.reset_session();
                self.remove_notes_file();
                // The session ended for good: a login again is a new device, and may be
                // another account's.
                self.forget_push();
                self.reopen_room = None;
                let mut form = LoginForm::new(reason)
                    .browser_login(self.browser_login)
                    .code_login(Action::LoginQr.available_on(self.platform));
                if let Some(untold) = untold {
                    form.show_code(*untold);
                }
                self.open_modal(Modal::Login(form));
            }
            MatrixEvent::Blocked { hold, reason } => {
                // Not the session's end: what it keeps here (the notes on disk, push)
                // stays for when it opens again.
                self.composer.set_selection(None);
                let untold = self.qr_login_to_tell();
                self.stash_for_session_reset(true);
                self.reset_session();
                let mut form = LoginForm::blocked(hold, reason)
                    .browser_login(self.browser_login)
                    .code_login(Action::LoginQr.available_on(self.platform));
                if let Some(untold) = untold {
                    form.show_code(*untold);
                }
                self.open_modal(Modal::Login(form));
            }
            MatrixEvent::NeedReauth { target, reason } => {
                // Soft logout: keep notes.json on disk until reauth, as with saved.json.
                self.composer.set_selection(None);
                // The same login goes on after it (the form keeps the account): a
                // recovery key on screen is shown again then, as it cannot be later.
                let shown_key = self.take_shown_recovery_key();
                let room_open = self.open_room_id().is_some();
                let last = self.stash_for_session_reset(true);
                self.tell_last_drafts(last);
                self.reset_session();
                self.first_room.login_again_asked(room_open);
                self.devices.pending_key = shown_key;
                self.note_whose_login_ended(&target.user_id);
                let form = LoginForm::reauth(target, reason).browser_login(self.browser_login);
                self.open_modal(Modal::Login(form));
            }
            MatrixEvent::LoggedOut => {
                self.composer.set_selection(None);
                self.caught_up = false;
                self.forget_what_the_account_kept();
                // The SDK holds the stores open until the page goes: the next start
                // deletes them.
                if self.platform.is_browser() {
                    self.os_requests.push(OsRequest::Reload);
                }
            }
            MatrixEvent::LoginFailed(error) => {
                if let Some(Modal::Login(form)) = &mut self.modal {
                    form.leave_code();
                    form.browser_url = None;
                    form.set_attempt_error(error);
                }
            }
            MatrixEvent::LoginTooLateToStop => {
                if let Some(Modal::Login(form)) = &mut self.modal {
                    // A login by a code asked for in the moment since Esc was not taken;
                    // should it have been after all, nobody would see its code.
                    let by_code = form.code.is_some();
                    form.stopped_too_late();
                    if by_code {
                        self.send_matrix(MatrixCmd::CancelLogin);
                    }
                }
            }
            MatrixEvent::EarlierStores(count) => self.earlier_stores = count,
            MatrixEvent::DraftsCameBack { places, note } => self.on_drafts_came_back(places, note),
            MatrixEvent::DraftsKept { user_id, places } => self.on_drafts_kept(&user_id, places),
            MatrixEvent::Queued {
                request,
                queued,
                drafts,
            } => self.on_queued(request, queued, drafts),
            MatrixEvent::SessionSaved(saved) => {
                if !saved && !self.session_unsaved {
                    self.show_toast(SESSION_UNSAVED_LONG);
                }
                self.session_unsaved = !saved;
            }
            // In the browser the page goes there itself, and comes back with the
            // answer: its address is not shown (it holds the login's state). Only while
            // the login is under way: one given up (Esc) does not leave the page.
            MatrixEvent::BrowserLoginUrl(url) if self.platform.is_browser() => {
                if let Some(Modal::Login(form)) = &self.modal
                    && form.busy.is_some()
                {
                    self.os_requests.push(OsRequest::Navigate(url));
                }
            }
            MatrixEvent::BrowserLoginBack { homeserver, again } => {
                if let Some(Modal::Login(form)) = &mut self.modal {
                    if let Some(homeserver) = homeserver
                        && !form.is_reauth()
                    {
                        form.homeserver = LineEdit::from(homeserver);
                    }
                    // The login starts again by itself (`invalid_client`): under way, as
                    // if the user had asked; Esc gives it up.
                    if again && form.busy.is_none() {
                        form.busy = Some("Going to the login page…".to_owned());
                    }
                }
            }
            MatrixEvent::LoginQr { request, step } => self.on_qr_login(request, step),
            MatrixEvent::BrowserLoginUrl(url) => {
                self.open_externally(url.clone());
                if let Some(Modal::Login(form)) = &mut self.modal {
                    form.browser_url = Some(url);
                }
            }
            MatrixEvent::WorkerCrashed => self.on_worker_crashed(false),
            MatrixEvent::WorkerCrashing => self.worker_crashing = true,
            MatrixEvent::WorkerNeedsRestart => self.on_worker_stopped_with(
                "Previous connection did not finish shutting down; please restart matrix-rat.",
            ),
            MatrixEvent::SessionRestarting => {
                self.session_restarting = true;
                self.stash_sent_drafts_for_restart();
                let rescue = self.clear_in_flight_for_restart();
                self.sync = Some(SyncStatus::Connecting);
                match (rescue.returned_files, rescue.restored_text) {
                    (true, true) => {
                        self.show_toast(
                            "Connection restarting; attached files and unsent message were kept",
                        );
                    }
                    (true, false) => {
                        self.show_toast(
                            "Connection restarting; attached files were returned to the composer",
                        );
                    }
                    (false, true) => {
                        self.show_toast("Connection restarting; your unsent message was kept");
                    }
                    (false, false) => {}
                }
                self.dirty = true;
            }
            MatrixEvent::NewLogin => self.first_room.logged_in(),
            MatrixEvent::LoggedIn { user_id } => {
                let first_login = self.user_id.is_none();
                let restarted = !first_login || self.worker_restarted || self.session_restarting;
                // Only clear in-flight work here if neither `on_worker_crashed` nor
                // `SessionRestarting` already ran it (prevents duplicating handed files
                // or falsely failing running work).
                let already_cleared = self.worker_restarted || self.session_restarting;
                self.worker_restarted = false;
                self.session_restarting = false;
                self.worker_state = WorkerState::Running;
                if restarted && !already_cleared {
                    let rescue = self.clear_in_flight_for_restart();
                    match (rescue.returned_files, rescue.restored_text) {
                        (true, true) => {
                            self.show_toast(
                                "Connection restarted; attached files and unsent message were kept",
                            );
                        }
                        (true, false) => {
                            self.show_toast(
                                "Connection restarted; attached files were returned to the composer",
                            );
                        }
                        (false, true) => {
                            self.show_toast(
                                "Connection restarted; your unsent message was returned to the composer",
                            );
                        }
                        (false, false) => {}
                    }
                }
                if self.login_too_late_to_stop() {
                    self.show_toast("It was too late to stop: this device is logged in");
                }
                if matches!(self.modal, Some(Modal::Login(_))) {
                    self.modal = None;
                }
                if first_login {
                    if self.bookmarks.stored {
                        self.load_saved(&user_id);
                        self.recent_emoji =
                            crate::emoji::RecentEmoji::load(self.storage.as_ref(), &user_id);
                    } else {
                        self.recent_emoji = crate::emoji::RecentEmoji::for_owner(&user_id);
                    }
                    self.load_notes(&user_id);
                }
                self.explicit_logout = false;
                #[cfg(not(target_family = "wasm"))]
                if !self.is_demo() && !self.offline_drafts.is_file_applied_for(&user_id) {
                    self.pending_drafts_load_user = Some(user_id.clone());
                    self.offline_drafts.file_due_for(&user_id);
                }
                self.user_id = Some(user_id);
                self.send_matrix(MatrixCmd::Previews(self.room_previews));
                self.logged_out = false;
                self.caught_up = false;
                self.session_started = Some(Instant::now());
                self.unread.session_begins();
                self.discover_push();
                self.flush_offline_drafts();
                self.reopen_begun_chat();
                if restarted {
                    self.resume_after_restart();
                }
                self.maybe_open_startup_target();
            }
            MatrixEvent::CaughtUp => {
                self.caught_up = true;
                self.unread.caught_up();
                self.follow_first_room();
            }
            MatrixEvent::SyncTrouble(trouble) => self.sync_trouble = Some(trouble),
            MatrixEvent::Sync(status) => {
                self.sync = Some(status);
                if self.sync == Some(SyncStatus::Synced) {
                    // The connection is back: older history that could not be loaded is
                    // asked for again: at once if its place is on screen (also in a full
                    // view, where only scrolling up asks otherwise), else once it is.
                    if self.timeline.older_failed.take().is_some() {
                        self.timeline.auto_fill_failed = false;
                        self.timeline.older_armed |= self.timeline.at_top;
                        self.dirty = true;
                    }
                    // So is a short slice's newer end, which stopped filling at a failure.
                    if std::mem::take(&mut self.timeline.empty_forward_batches) > 0 {
                        self.dirty = true;
                    }
                    self.maybe_open_startup_target();
                }
            }
            MatrixEvent::Rooms(rooms) => {
                self.rooms_received = true;
                self.apply_rooms(rooms);
                self.apply_pending_restored_drafts();
                self.saved_rooms_arrived();
                // A room that was just joined or created is opened when it is listed.
                self.open_pending_room();
                self.search_check_room();
                self.maybe_open_startup_target();
                self.follow_first_room();
                self.tell_interrupted_uploads();
                self.tell_waited();
            }
            MatrixEvent::Recovery(status) => {
                // The latest word counts: a device that got its keys meanwhile (by a
                // verification) is not asked for the key any more. Asked once a session.
                // A popup for it that is open already (by hand) is the one asked.
                self.recovery_due = status == RecoveryStatus::NeedsKey
                    && !self.recovery_prompted
                    && !matches!(self.modal, Some(Modal::Recovery(_)));
                self.recovery_prompt_tick();
            }
            MatrixEvent::RecoverResult(Ok(recovered)) => {
                self.devices.key_at_work = false;
                if matches!(self.modal, Some(Modal::Recovery(_))) {
                    self.modal = None;
                }
                // Asked and answered: not asked for again this session, also when the
                // window was opened by hand before any prompt.
                self.recovery_prompted = true;
                self.recovery_due = false;
                self.show_toast(match recovered {
                    Recovered::All => "Encrypted history unlocked",
                    Recovered::NotTheMainKey => {
                        "Unlocked, but verify this device too, with one that is verified: your \
                         recovery key does not hold your account's main key."
                    }
                });
                self.maybe_open_startup_target();
            }
            MatrixEvent::RecoverResult(Err(error)) => {
                self.devices.key_at_work = false;
                match &mut self.modal {
                    Some(Modal::Recovery(form)) => {
                        form.busy = false;
                        form.error = Some(error);
                    }
                    _ => self.show_toast(format!("Recovery failed: {error}")),
                }
            }
            MatrixEvent::Timeline {
                room_id,
                generation,
                messages,
                reached_start,
                detached,
            } => {
                if self.pending_jump.as_ref().is_some_and(|pending| {
                    pending.generation == generation && pending.room_id == room_id
                }) {
                    self.on_jump_arrived(generation, room_id, messages, reached_start, detached);
                } else if generation == self.generation
                    && self.room_id().as_deref() == Some(&room_id)
                {
                    let messages = self.place_unread_line(messages, detached.is_some());
                    let messages = self.thread_snapshot(messages, reached_start);
                    let messages = self.with_big_uploads(messages, detached.is_some());
                    let same_timeline = self.timeline.generation == Some(generation);
                    self.apply_timeline(messages, same_timeline);
                    self.timeline.generation = Some(generation);
                    self.forget_notes_of_deleted();
                    self.sync_pinned_flags(&room_id);
                    self.sync_saved_flags(&room_id);
                    self.search_sync();
                    // Only adds: a timeline short of the start says nothing of what was
                    // loaded before. Forgetting it takes a `TimelineReset`.
                    self.timeline.reached_start |= reached_start;
                    match detached {
                        Some(info) => {
                            self.timeline.detached = true;
                            self.timeline.reached_end |= info.reached_end;
                        }
                        None => {
                            self.timeline.detached = false;
                            self.timeline.detached_new = 0;
                            self.timeline.reached_end = false;
                            self.timeline.loading_newer = false;
                            self.timeline.want_newer = false;
                        }
                    }
                }
            }
            MatrixEvent::TimelineReset {
                room_id,
                generation,
            } => {
                // The timeline that follows says afresh whether the start is loaded, and,
                // for a slice around an event, whether the end is (a live view's end is
                // never asked for, and stays unreached). Any pagination request the worker
                // was running for this view may have been aborted across a reset or
                // restore, so the app can ask again.
                if generation == self.generation && self.room_id().as_deref() == Some(&room_id) {
                    self.timeline.generation = None;
                    self.timeline.reached_start = false;
                    self.timeline.empty_batches = 0;
                    self.timeline.auto_fill_failed = false;
                    self.timeline.loading_older = false;
                    self.timeline.older_failed = None;
                    self.timeline.older_failures = 0;
                    self.timeline.reached_end = false;
                    self.timeline.empty_forward_batches = 0;
                    self.timeline.loading_newer = false;
                    self.reset_thread_start_confirmed();
                    self.cancel_viewer_dig_on_reset();
                    self.cancel_search_dig_on_reset();
                }
            }
            MatrixEvent::DetachedNew { generation, count } => {
                if generation == self.generation && self.timeline.detached {
                    self.timeline.detached_new = count;
                }
            }
            MatrixEvent::JumpFailed { generation, reason } => {
                self.on_jump_failed(generation, reason);
            }
            MatrixEvent::Paginated {
                generation,
                reached_start,
            } => {
                if generation == self.generation {
                    // Did this request bring anything to show?
                    // (The messages on screen: a thread's while one is open.)
                    let shown = self.messages().len();
                    let view = &mut self.timeline;
                    view.loading_older = false;
                    view.older_failed = None;
                    view.older_failures = 0;
                    view.reached_start |= reached_start;
                    let grew = shown > view.count_at_request;
                    view.empty_batches = if grew {
                        0
                    } else {
                        view.empty_batches.saturating_add(1)
                    };
                    if grew || view.reached_start {
                        view.auto_fill_failed = false;
                    }
                    self.search_after_load();
                    self.viewer_after_load();
                }
            }
            MatrixEvent::PaginateFailed {
                generation,
                newer: true,
            } => {
                // Not the end of the slice: scrolling down asks again. Filling the view by
                // itself stops at once (asking a failing server again and again brings
                // nothing) until the sync is back. Only a request in flight counts (a
                // late refusal of a restart does not).
                if generation == self.generation {
                    let view = &mut self.timeline;
                    if std::mem::take(&mut view.loading_newer) {
                        view.empty_forward_batches = MAX_EMPTY_FORWARD;
                    }
                    self.dirty = true;
                }
            }
            MatrixEvent::PaginateFailed {
                generation,
                newer: false,
            } => {
                if generation == self.generation {
                    let view = &mut self.timeline;
                    let was_loading = view.loading_older;
                    view.loading_older = false;
                    // Only a load that was actually in flight counts: a late refusal
                    // emitted during `SessionRestarting` backoff must neither stop
                    // auto-fill for the reconnected session nor say its history failed.
                    // A failure is not the start: the view says so, and asks again once
                    // the sync is back, the user scrolls up, or its pause is over.
                    if was_loading {
                        view.older_armed = false;
                        view.auto_fill_failed = true;
                        view.older_failed = Some(crate::time::Instant::now());
                        view.older_failures = view.older_failures.saturating_add(1);
                    }
                    self.search_after_load_failed();
                    self.viewer_after_load_failed();
                    self.dirty = true;
                }
            }
            MatrixEvent::PaginatedForwards {
                generation,
                reached_end,
            } => {
                if generation == self.generation {
                    let shown = self.messages().len();
                    let view = &mut self.timeline;
                    view.loading_newer = false;
                    view.reached_end |= reached_end;
                    let grew = shown > view.forward_count_at_request;
                    view.empty_forward_batches = if grew {
                        0
                    } else {
                        view.empty_forward_batches.saturating_add(1)
                    };
                }
            }
            MatrixEvent::Typing { generation, names } => {
                if generation == self.generation
                    && let Some(room) = self.open_index().and_then(|open| self.rooms.get_mut(open))
                {
                    room.typing = (!names.is_empty()).then(|| names.join(", "));
                }
            }
            MatrixEvent::ActionFailed(error) => {
                self.show_toast(error);
            }
            MatrixEvent::Error(error) => {
                self.sync = Some(SyncStatus::Error(error.clone()));
                self.show_toast(error);
            }
            MatrixEvent::Image { key, full, result } => {
                self.images.on_loaded(&key, full, result);
            }
            MatrixEvent::ImageBytes {
                key,
                full,
                bytes,
                mime,
                original,
                target,
                moves,
                from_full,
            } => {
                self.images
                    .on_image_bytes(&key, full, bytes, mime, original, target, moves, from_full);
            }
            MatrixEvent::BrowserAnim { key, result } => {
                self.images.on_browser_anim(&key, result);
                self.dirty = true;
            }
            MatrixEvent::Avatar { url, result } => self.images.on_avatar(&url, result),
            MatrixEvent::AvatarBytes {
                url,
                bytes,
                mime,
                original,
            } => {
                self.images.on_avatar_bytes(&url, bytes, mime, original);
            }
            MatrixEvent::EmotePicture { url, result } => self.images.on_emote(&url, result),
            MatrixEvent::Animation {
                key,
                viewer,
                job,
                result,
            } => self.on_animation(&key, viewer, job, result),
            MatrixEvent::EmoteBytes {
                url,
                bytes,
                mime,
                original,
            } => {
                self.images.on_emote_bytes(&url, bytes, mime, original);
            }
            MatrixEvent::LinkPreview { url, result } => self.on_link_preview(&url, result),
            MatrixEvent::Spaces(spaces) => self.apply_spaces(spaces),
            MatrixEvent::Notice(notice) => self.on_detailed_notice(notice),
            MatrixEvent::LateNotice(notice) => self.on_late_notice(notice),
            MatrixEvent::SuppressedNotice { room_id } => {
                self.detailed_notices
                    .insert(room_id.clone(), Instant::now());
                self.count_notices
                    .retain(|(_, waiting)| waiting.room_id != room_id);
            }
            MatrixEvent::NoticeClicked { room_id, event } => {
                self.on_notice_click(&room_id, event);
            }
            MatrixEvent::FileSaved { key, open, result } => self.on_file_saved(key, open, result),
            MatrixEvent::AudioFetched { id, result } => self.on_audio_fetched(id, result),
            MatrixEvent::VideoFetched { id, result } => self.on_video_fetched(id, result),
            MatrixEvent::SpeechFetched { id, result } => self.on_speech_fetched(id, result),
            MatrixEvent::Security(security) => self.on_security(security),
            MatrixEvent::Verification(update) => self.on_verification(update),
            MatrixEvent::CrossSigningSetUp(result) => self.on_cross_signing_set_up(result),
            MatrixEvent::UploadLimit(bytes) => self.attach.limit = Some(bytes),
            MatrixEvent::FilesNotSent { send, reason } => self.on_files_not_sent(send, &reason),
            MatrixEvent::FileOfSend { send, at, result } => {
                self.on_file_of_send(send, at, result);
            }
            MatrixEvent::FileTakenOut { send, at, taken } => {
                self.on_file_taken_out(send, at, taken);
            }
            MatrixEvent::FilesSent(send) => self.on_files_sent(send),
            MatrixEvent::FilesPartlySent { send, from, reason } => {
                self.on_files_partly_sent(send, from, &reason);
            }
            MatrixEvent::FilesUnsure { send, from } => self.on_files_unsure(send, from),
            MatrixEvent::TextQueued(send) => self.draft_queued(drafts::Hand::Text(send)),
            // While the worker crashes, the crash's rescue gives it back with the others.
            MatrixEvent::TextNotSent { .. } if self.worker_crashing => {}
            MatrixEvent::TextNotSent { send, reason } => {
                self.draft_not_sent(drafts::Hand::Text(send), &reason);
            }
            MatrixEvent::TextUnsure(send) => self.on_text_unsure(send),
            MatrixEvent::EditQueued(send) => self.on_edit_queued(send),
            MatrixEvent::EditNotSent { send, reason } => self.on_edit_not_sent(send, &reason),
            MatrixEvent::EditUnsure(send) => self.on_edit_unsure(send),
            MatrixEvent::MessageWent { number, event_id } => {
                self.on_message_went(number, event_id);
            }
            MatrixEvent::MessagesFound(found) => self.on_messages_found(found),
            // Whoever logged out was asked before, and the login form is there by now.
            MatrixEvent::NotSent(_) if self.logged_out => {}
            // The toast of the crash follows at once.
            MatrixEvent::NotSent(said) if self.worker_crashing => self.tell_until_read(&said),
            MatrixEvent::NotSent(said) => self.show_toast(said),
            MatrixEvent::AloneUnsure(what) => self.on_alone_unsure(what),
            MatrixEvent::SendsWait { room_id, waiting } => self.on_sends_wait(room_id, waiting),
            MatrixEvent::BigUpload(update) => self.on_big_upload(update),
            MatrixEvent::BigUploadsInterrupted { uploads, more } => {
                self.on_big_uploads_interrupted(uploads, more);
            }
            MatrixEvent::Waited(waited) => self.on_waited(waited),
            MatrixEvent::RoomMembers {
                room_id,
                members,
                can_mention_room,
            } => self.on_room_members(room_id, members, can_mention_room),
            MatrixEvent::Draft {
                room_id,
                thread,
                text,
            } => self.draft_told((room_id, thread), text),
            MatrixEvent::DraftSaved { room_id, thread } => self.on_draft_saved(room_id, thread),
            MatrixEvent::DraftNotSaved { room_id, thread } => {
                self.on_draft_not_saved(room_id, thread);
            }
            MatrixEvent::Manage(event) => self.on_manage(event),
            MatrixEvent::SearchResults {
                generation,
                hits,
                done,
                note,
            } => self.on_search_results(generation, hits, done, note),
            MatrixEvent::SearchHistory(run) => self.history_run = run,
            MatrixEvent::IgnoredUsers(users) => self.on_ignored_users_list(users),
            MatrixEvent::EmotePacks { room_id, catalog } => self.on_emote_packs(room_id, catalog),
            MatrixEvent::ImagePackGlobalResult {
                room_id,
                state_key,
                enabled,
                result,
            } => self.on_image_pack_global_result(&room_id, &state_key, enabled, result),
            MatrixEvent::Threads(page) => self.on_threads(page),
            MatrixEvent::ThreadsFailed {
                room_id,
                generation,
            } => self.on_threads_failed(&room_id, generation),
            MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored,
                result,
            } => self.on_ignore_result(request, user_id, ignored, result),
            MatrixEvent::ReportResult(result) => self.on_report_result(result),
            MatrixEvent::UserSearchResults {
                generation,
                results,
                more,
            } => self.on_user_search_results(generation, results, more),
            MatrixEvent::DirectoryResults(page) => self.on_directory_results(page),
            MatrixEvent::DirectoryError {
                generation,
                message,
            } => self.on_directory_error(generation, message),
            MatrixEvent::Source { request, result } => self.on_event_source(request, result),
            MatrixEvent::EditHistory { request, result } => self.on_edit_history(request, result),
            MatrixEvent::RoomPower { room_id, power } => {
                let known = power.levels_known;
                if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id) {
                    room.power = power;
                }
                if known {
                    self.on_permissions_arrived(&room_id);
                }
            }
            MatrixEvent::RoomBridges { room_id, networks } => {
                // A bridged room is not upgraded from its info.
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.room_id == room_id
                {
                    info.set_bridged(!networks.is_empty());
                }
                if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id)
                    && room.bridges != networks
                {
                    room.bridges = networks;
                    self.dirty = true;
                }
            }
            MatrixEvent::PinnedEvents { room_id, ids } => self.on_pinned_events(room_id, ids),
            MatrixEvent::PinnedList {
                room_id,
                items,
                error,
            } => self.on_pinned_list(room_id, items, error),
            MatrixEvent::ForwardResult {
                to_room_id,
                to_room_name,
                result,
            } => {
                self.on_forward_result(to_room_id, to_room_name, result);
            }
            MatrixEvent::TryEnded { attempt, open } => self.direct_retries.ended(attempt, open),
            MatrixEvent::Devices(event) => self.on_devices_event(event),
            MatrixEvent::Keywords(event) => self.on_keywords_event(event),
            MatrixEvent::Push(event) => self.on_push_event(event),
            MatrixEvent::Identity(event) => self.on_identity_event(event),
            MatrixEvent::Saved(event) => self.on_saved_event(event),
            // Answers for `matrix-rat serve`; the app never asks for them.
            #[cfg(not(target_family = "wasm"))]
            MatrixEvent::Agent(_) => {}
            MatrixEvent::Collect(event) => self.on_collect(event),
            MatrixEvent::DoctorStoreSizes { generation, sizes } => {
                self.on_doctor_store_sizes(generation, sizes);
            }
            MatrixEvent::DoctorMediaMetrics {
                generation,
                metrics,
            } => self.on_doctor_media_metrics(generation, metrics),
            MatrixEvent::DecryptionRetried {
                event_id, result, ..
            } => self.on_decryption_retried(&event_id, result),
            MatrixEvent::OwnProfile(profile) => self.on_own_profile(profile),
            MatrixEvent::OwnProfileResult { what, result } => {
                self.on_own_profile_result(what, result);
            }
            MatrixEvent::UserProfile { request, result } => {
                self.on_user_profile(request, result.map(|p| *p));
            }
            MatrixEvent::CallRinging(ring) => {
                self.ringing_call = Some(ring.clone());
                if !self.window_focused {
                    self.on_notice(crate::matrix::Notice {
                        room_id: ring.room_id.clone(),
                        room: ring.room_name.clone(),
                        sender: ring.caller.clone(),
                        body: "Incoming call".to_owned(),
                        highlight: true,
                        thread: None,
                    });
                }
                if !self.chat_in_sight() {
                    self.show_toast(format!(
                        "Incoming call from {} in {}",
                        ring.caller, ring.room_name
                    ));
                }
            }
            MatrixEvent::CallStoppedRinging { room_id, event_id } => {
                if self
                    .ringing_call
                    .as_ref()
                    .is_some_and(|ring| ring.room_id == room_id && ring.event_id == event_id)
                {
                    self.ringing_call = None;
                }
            }
            MatrixEvent::CallDeclineResult { result, .. } => match result {
                Ok(()) => self.show_toast("Call declined"),
                Err(_) => self.show_toast("Could not decline call"),
            },
            MatrixEvent::CallLink { result, .. } => {
                match result
                    .ok()
                    .and_then(|url| crate::matrix::checked_matrix_to_url(&url))
                {
                    Some(url) => self.open_externally(url),
                    None => self.show_toast("Could not open call link"),
                }
            }
            MatrixEvent::DateEvent {
                request,
                room_id,
                result,
            } => {
                if self
                    .pending_date_jump
                    .as_ref()
                    .is_some_and(|(req, rid)| *req == request && *rid == room_id)
                {
                    self.pending_date_jump = None;
                    match result {
                        Ok(event_id) => self.jump_to_event(room_id, event_id, None),
                        Err(crate::matrix::DateJumpError::NotFound) => {
                            self.show_toast("No messages on or after that date");
                        }
                        Err(crate::matrix::DateJumpError::Unsupported) => {
                            self.show_toast(
                                "Homeserver does not support jumping that far back by date",
                            );
                        }
                        Err(crate::matrix::DateJumpError::Failed) => {
                            self.show_toast("Could not look up that date");
                        }
                    }
                }
            }
        }
        // A menu about something that is gone closes.
        self.menu_follow();
        self.prune_pending_pastes();
    }

    /// Replaces the room list with the server's, keeping what belongs to the UI (drafts,
    /// loaded messages) and keeping the same room open even if its position changed.
    fn apply_rooms(&mut self, summaries: Vec<RoomSummary>) {
        // An old room whose new room is joined is not listed (see `replaced`).
        let summaries = self.leave_out_replaced(summaries);
        let mut open_id = self.room().map(|room| room.id.clone());
        let prev_open_id = open_id.clone();
        // With no chat open, `active` is the room that was left: followed to its new
        // place like the open one, but never opened.
        let left_id = self
            .chat_closed
            .then(|| self.rooms.get(self.active))
            .flatten()
            .map(|room| room.id.clone());
        // Rooms arrive in batches. If all we could show so far was a pending invite or
        // knock, look again: a real conversation is the better default.
        let mut switched_from_pending = false;
        if self.auto_opened && self.room().is_some_and(|room| room.is_pending()) {
            open_id = None;
            switched_from_pending = true;
        }
        let cursor_id = self
            .cursor_room()
            .and_then(|i| self.rooms.get(i))
            .map(|room| room.id.clone());
        let old_kinds: std::collections::HashMap<String, RoomKind> = self
            .rooms
            .iter()
            .map(|room| (room.id.clone(), room.kind))
            .collect();
        let drawn_rooms = self.drawn_rooms();
        // Before the first list there is nothing to compare with: no news then.
        let had_rooms = !self.rooms.is_empty();
        let mut risen = Vec::new();
        let mut ended_calls = Vec::new();
        let mut chat_came = false;
        let mut old: std::collections::HashMap<String, Room> = self
            .rooms
            .drain(..)
            .map(|room| (room.id.clone(), room))
            .collect();
        self.rooms = summaries
            .into_iter()
            .map(|summary| {
                let kind = match summary.category {
                    RoomCategory::Invite => RoomKind::Invite,
                    RoomCategory::Knock => RoomKind::Knock,
                    RoomCategory::Favourite => RoomKind::Favourite,
                    RoomCategory::Person => RoomKind::Person,
                    RoomCategory::Room => RoomKind::Room,
                    RoomCategory::LowPriority => RoomKind::LowPriority,
                };
                let known = old.remove(&summary.id);
                // The server counts what the account's rules say deserves a
                // notification. A count that went up is news, on any server.
                if let Some(room) = &known
                    && had_rooms
                    && !kind.is_pending()
                    && summary.server_notifications > room.server_count
                    && self
                        .session_started
                        .is_some_and(|at| at.elapsed() >= SESSION_SETTLE)
                {
                    risen.push(crate::matrix::Notice {
                        room_id: summary.id.clone(),
                        room: summary.name.clone(),
                        sender: String::new(),
                        thread: None,
                        body: match summary.server_notifications {
                            1 => "New message".to_owned(),
                            n => format!("{n} new messages"),
                        },
                        highlight: summary.mention,
                    });
                }
                let had_call = known.as_ref().is_some_and(|r| r.call_participants > 0);
                chat_came |= summary.direct && !known.as_ref().is_some_and(|r| r.direct);
                let mut room = known.unwrap_or_else(|| Room::new(&summary.id, &summary.name, kind));
                room.server_count = summary.server_notifications;
                room.name = summary.name;
                room.kind = kind;
                room.unread = summary.notifications.min(u32::MAX as u64) as u32;
                room.marked_unread = self.unread.settle(&summary.id, summary.marked_unread);
                room.bold = summary.unread;
                room.mention = summary.mention;
                room.mentions = summary.mentions.min(u32::MAX as u64) as u32;
                room.avatar = summary.avatar;
                room.preview = summary.preview;
                room.alias = summary.alias;
                room.direct = summary.direct;
                room.muted = summary.muted;
                room.encrypted = summary.encrypted;
                room.call_participants = summary.call_participants;
                room.lineage = summary.lineage;
                if had_call && summary.call_participants == 0 {
                    ended_calls.push(room.id.clone());
                }
                room
            })
            .collect();
        self.places_follow_rooms(drawn_rooms);

        if chat_came {
            self.direct_chat_came();
        }

        // What is left over is gone from the list, and its drafts with it. An old room
        // left out as replaced is not gone: it keeps its drafts. The gallery of either
        // closes, and a recording for a room that is gone ends (see `end_work_in`).
        for room_id in old.keys() {
            let replaced = self.is_left_out(room_id);
            if !replaced {
                self.forget_what_is_written_in(room_id);
            }
            self.end_work_in(room_id, replaced);
        }
        if self.ringing_call.as_ref().is_some_and(|ring| {
            ended_calls.contains(&ring.room_id) || old.contains_key(&ring.room_id)
        }) {
            self.ringing_call = None;
        }

        // Held back for a moment: if the full notification (with sender and text)
        // arrives for the same room, it is shown instead.
        let now = Instant::now();
        self.count_notices
            .extend(risen.into_iter().map(|notice| (now, notice)));

        let position = |rooms: &[Room], id: &Option<String>| {
            id.as_ref()
                .and_then(|id| rooms.iter().position(|room| room.id == *id))
        };
        let was_pending = open_id
            .as_ref()
            .and_then(|id| old_kinds.get(id))
            .is_some_and(|kind| kind.is_pending());
        let mut reopened = None;
        match position(&self.rooms, &open_id) {
            Some(index) => {
                self.active = index;
                if self
                    .rooms
                    .get(index)
                    .is_some_and(|r| r.unread == 0 && !r.bold && !r.mention)
                {
                    self.timeline.hidden_read_state = None;
                }
                // An accepted invitation or approved knock becomes a room with messages to load.
                if was_pending && !self.rooms[index].is_pending() {
                    let id = self.rooms[index].id.clone();
                    self.clear_room_notice_cooldown(&id);
                    self.timeline = TimelineState::default();
                    self.begin_unread_line();
                    self.request_timeline();
                    self.request_members_for_open_room();
                }
            }
            // The user closed the chat: a new list opens none, whatever became of the
            // room that was left (its place is found below, with the cursor's).
            None if self.chat_closed => {}
            None => {
                // The open room is gone (or this is the first list): show the first one
                // that is a real conversation, with its own draft. A draft for the
                // vanished room has nowhere to go.
                self.auto_opened = true;
                self.threads.open = None;
                self.close_timeline_viewer();
                // (An empty list decides nothing about the room to open again.)
                let again = (!self.rooms.is_empty())
                    .then(|| self.reopen_room.take())
                    .flatten()
                    .and_then(|id| {
                        self.rooms
                            .iter()
                            .position(|room| room.id == id && !room.is_pending())
                    });
                self.active = again
                    .or_else(|| self.rooms.iter().position(|room| !room.is_pending()))
                    .unwrap_or(0);
                reopened = again;
                if open_id.is_none() {
                    self.first_room_opened(again.is_some());
                }
                self.timeline = TimelineState::default();
                self.row_cache = None;
                self.places_leave_messages();
                if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                    self.end_edit();
                }
                self.compose_mode = ComposeMode::Normal;
                self.typing_sent = None;
                if open_id.is_some() {
                    let (draft, new_id) = self
                        .rooms
                        .get_mut(self.active)
                        .map(|room| (std::mem::take(&mut room.draft), Some(room.id.clone())))
                        .unwrap_or((String::new(), None));
                    self.composer.set_text(&draft);
                    if let Some(id) = new_id {
                        self.restore_room_marks(&id);
                    } else {
                        self.clear_completion_marks();
                    }
                } else {
                    // First list or auto-switched off a pending invite or knock: restore
                    // the newly opened room's draft when nothing was typed yet; merge
                    // when both early typing and an in-memory draft exist (a stored one
                    // that arrives after `OpenRoom` is merged then); clear stale text when
                    // an auto-opened pending room vanished leaving no rooms.
                    match self.rooms.get_mut(self.active) {
                        Some(room) if room.is_pending() => {}
                        Some(room) => {
                            let draft = std::mem::take(&mut room.draft);
                            let id = room.id.clone();
                            let scope = (id.clone(), None);
                            if self.composer.text().trim().is_empty() {
                                self.composer.set_text(&draft);
                                self.restore_room_marks(&id);
                            } else {
                                self.merge_saved_draft(&scope, &draft, true);
                            }
                        }
                        None => {
                            if switched_from_pending {
                                self.composer.set_text("");
                                self.clear_completion_marks();
                            }
                        }
                    }
                }
                self.begin_unread_line();
                self.request_timeline();
                self.request_members_for_open_room();
                if let Some(id) = self.open_room_id().map(str::to_owned)
                    && prev_open_id.as_deref() != Some(id.as_str())
                {
                    self.clear_room_notice_cooldown(&id);
                }
            }
        }
        if let Some(index) = reopened.or_else(|| position(&self.rooms, &cursor_id))
            && let Some(at) = self.visible_rooms().iter().position(|i| *i == index)
        {
            self.sidebar.cursor = at;
            // It may be far down the list.
            self.sidebar.reveal_cursor |= reopened.is_some();
        }
        if self.chat_closed {
            // The room that was left, where it is now; if it is gone, the one under
            // the cursor is as good a place to remember.
            self.active = position(&self.rooms, &left_id)
                .or_else(|| self.cursor_room())
                .unwrap_or(0);
        }
    }

    /// Esc: undo the most recent "mode" first, then head back to the composer; from
    /// there, with nothing left to cancel and no thread open, the chat closes (the
    /// `esc_closes_chat` setting).
    fn back(&mut self) {
        if self.help_open {
            self.help_open = false;
        } else if self.audio_loading() {
            // A sound's download is given up first: it is what is under way.
            self.stop_audio();
        } else if self.focus == Pane::Timeline && self.stop_selected_note() {
            // So is the program that runs for the selected message.
        } else if self.focus == Pane::Sidebar
            && (!self.sidebar.filter.is_empty()
                || self.sidebar.unread_only
                || self.sidebar.people_only)
        {
            self.sidebar.filter.clear();
            self.sidebar.filter_opened = false;
            self.sidebar.unread_only = false;
            self.sidebar.people_only = false;
            self.sidebar.cursor = 0;
            self.sidebar.reveal_cursor = true;
        } else if self.chat_closed {
            // Nothing is left to step back from: the room list is all there is.
            self.sidebar.filter_opened = false;
        } else if self.focus != Pane::Composer {
            self.set_focus(Pane::Composer);
        } else if self.compose_mode != ComposeMode::Normal {
            self.cancel_compose();
        } else if self.restore_aside_draft_on_cancel() {
            // Gives up the carried slash command and brings the saved draft back.
        } else if self.thread_open() {
            self.close_thread();
        } else if self.esc_closes_chat {
            self.close_chat();
        }
    }

    // ----- input ---------------------------------------------------------------------

    pub fn on_event(&mut self, event: InputEvent) {
        self.check_question();
        if let InputEvent::Mouse(mouse) = &event
            && self.is_second_click(mouse)
        {
            return;
        }
        let is_bar_tap = self.is_bar_tap(&event);
        let input = self.input_kind(&event);
        if self.drops_typed(input) {
            return self.wipe_typed(event);
        }
        let along = self.along(&event);
        if along == typed::Along::Nowhere {
            return;
        }
        let before = self.keys_place();
        self.look_at_unseen_draft(input);
        self.look_at_files_back(input);
        self.look_at_edit_back(input);
        self.show_open_field(&event);
        self.typing_from = Some(self.composer_mark());
        self.first_room_used(&event);
        self.asking.by_held_key =
            matches!(&event, InputEvent::Key(key) if key.kind == KeyEventKind::Repeat);
        self.asking.stays = false;
        match event {
            _ if along == typed::Along::NewLine => {
                self.perform(Action::Newline);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Key(key) if key.kind != KeyEventKind::Release => {
                if !is_bar_tap {
                    self.key_between_clicks();
                }
                self.on_key(key);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Mouse(mouse) => {
                self.take_mouse(mouse);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Scroll { column, row, lines } => {
                self.scroll_at(column, row, ScrollAmount::Lines(lines));
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Paste(mut text) => {
                self.enter_let_go();
                // A secret is taken as it is; everything else goes the usual way.
                if !self.paste_secret(&text) {
                    self.on_paste(&text);
                }
                // It may have been a password.
                zeroize::Zeroize::zeroize(&mut text);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Edit { mut text, cursor } => {
                // Typed into the shell's own field: what typing runs after runs only
                // if the draft changed (no typing notice for a moved caret).
                if self.on_edit(&text, cursor) {
                    self.drafts.edited_now();
                    self.update_typing();
                    self.note_draft();
                }
                // It may have been a password.
                zeroize::Zeroize::zeroize(&mut text);
            }
            InputEvent::Shell(command) => {
                // (The Enter of an on-screen keyboard, which sends a slash command.)
                let enter = command == crate::input::ShellCommand::Submit;
                let place = self.enter_place();
                self.on_shell(command);
                if enter {
                    self.note_enter(place);
                }
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Resize(..) => {
                // A resized terminal may have dropped kitty pictures it was sent.
                // Half-block grids live in memory and stay valid whenever a picture's
                // cell dimensions did not change (e.g. a phone keyboard changing height).
                if self.images.is_kitty() {
                    self.images.forget_encoded();
                }
                self.dirty = true;
            }
            InputEvent::FocusGained => {
                // Back after a while: a sync that stalled meanwhile is seen to now, not
                // after the worker's watchdog. The browser has its own (page shown again,
                // back online).
                if self
                    .focus_lost_at
                    .take()
                    .is_some_and(|at| at.elapsed() >= AWAY_NUDGE)
                    && !self.platform.is_browser()
                    && !self.logged_out
                    && self.worker_live()
                {
                    self.send_matrix(MatrixCmd::NudgeSyncAfterFocus);
                }
                self.window_focused = true;
                self.found.focus_reports = true;
                if let Some(room_id) = self.open_room_at_main_bottom().map(str::to_owned) {
                    self.clear_room_notice_cooldown(&room_id);
                }
                self.dirty = true;
            }
            InputEvent::FocusLost => {
                // Terminal: nobody watches the microphone from another window.
                // Browser: a plain `blur` fires while the microphone permission prompt
                // takes focus (dropping the first take); the web shell stops recordings
                // on `visibilitychange` -> hidden instead.
                if !self.platform.is_browser() {
                    self.stop_recording();
                }
                self.window_focused = false;
                self.focus_lost_at.get_or_insert_with(Instant::now);
                self.found.focus_reports = true;
                if self.composer.set_selection(None) {
                    self.dirty = true;
                }
                // Nobody watches what plays either: it is told to stop with the next draw.
                #[cfg(any(not(target_family = "wasm"), test))]
                if self.images.in_motion() {
                    self.dirty = true;
                }
            }
            // A key coming up: only presses (and their repeats) count.
            InputEvent::Key(_) => {}
        }
        self.asking.by_held_key = false;
        // A window or the help that was over the gallery's viewer or video, gone
        // meanwhile, closed: the gallery shows again.
        self.gallery_back();
        self.resume_timeline_viewer();
        self.prune_pending_pastes();
        // A replaced room kept in the list while it was open goes once another room is
        // open, however that came about (the list, the rooms bar, a key, the palette, a
        // command). Here, after the input is done with, not where a room is opened: what
        // opened it may still look rooms up by their place in the list.
        self.hide_left_replaced();
        self.typing_from = None;
        self.input_done(input, &before);
    }

    /// Whether what is typed goes into the message box: it has the focus, and nothing is over
    /// it (a popup, the help, the picture viewer or a video, which leave the focus there).
    pub(crate) fn typing_in_composer(&self) -> bool {
        self.focus == Pane::Composer
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
    }

    /// Mirrors a non-collapsed DOM text selection (or clears it) in the focused composer
    /// without moving the engine's caret.
    pub fn set_composer_selection(&mut self, range: Option<(usize, usize)>) {
        let next = range.filter(|_| self.typing_in_composer());
        if self.composer.set_selection(next) {
            self.dirty = true;
        }
    }

    /// Whose keys count where the focus is.
    fn focus_context(&self) -> Context {
        match self.focus {
            Pane::Sidebar => Context::Sidebar,
            Pane::Timeline => Context::Timeline,
            Pane::Composer => Context::Composer,
        }
    }

    /// What `key` is bound to where the focus is, if to anything. A letter or another character
    /// is text while the room list's filter is typed into, as it always is in the message box.
    fn bound_key(&self, key: KeyEvent) -> Option<Action> {
        let (code, mods) = keymap::normalize(key);
        let character = mods.is_empty() && matches!(code, KeyCode::Char(_));
        if character && self.focus == Pane::Sidebar && self.sidebar.typing_in_filter() {
            return None;
        }
        self.keymap.lookup(self.focus_context(), key)
    }

    /// Whether this key has a meaning in the current screen on [`self.platform`], so the
    /// browser shell should call `preventDefault` and hand it to [`Self::on_event`]
    /// instead of leaving it to the browser (docs/developers/WEB-PHASE-2.md §2, "Keys and mouse").
    ///
    /// Actions hidden on [`self.platform`] (such as `SearchEverywhere` on `Ctrl-G`,
    /// `Quit` on `Ctrl-Q`, `Suspend` on `Ctrl-Z` in the browser) return `false`.
    pub fn binds(&self, key: KeyEvent) -> bool {
        let (code, mods) = keymap::normalize(key);
        if self.is_keybinds_capturing() {
            return true;
        }
        if (self.modal.is_some()
            || self.help_open
            || self.images.viewer_open()
            || self.video_open())
            && self
                .keymap
                .lookup_popup_global(code, mods)
                .is_some_and(|a| a.available_on(self.platform))
        {
            return true;
        }
        if let Some(modal) = &self.modal {
            // The other chords with an arrow or the like are the browser's.
            let moves = matches!(code, KeyCode::Char(_)) && self.list_move(key).is_some();
            if moves || self.closes_again(key) {
                return true;
            }
            let modal_chord = match modal {
                Modal::RoomInfo(info) => {
                    lists::on_first_page(info)
                        && mods == KeyModifiers::ALT
                        && matches!(code, KeyCode::Char('i' | 'b' | 'r'))
                }
                Modal::Search(_) => self.find_bar_way_out(code, mods).is_some(),
                Modal::PollForm(_) => (code, mods) == (KeyCode::Delete, KeyModifiers::CONTROL),
                Modal::Emoji(_) => {
                    mods == KeyModifiers::ALT && matches!(code, KeyCode::Left | KeyCode::Right)
                }
                Modal::Settings(_)
                | Modal::Keybinds(_)
                | Modal::Palette(_)
                | Modal::QuickReact(_)
                | Modal::GlobalSearch(_)
                | Modal::Threads(_)
                | Modal::Keywords(_)
                | Modal::Stickers(_)
                | Modal::Gallery(_)
                | Modal::IgnoredUsers(_)
                | Modal::Menu(_)
                | Modal::Login(_)
                | Modal::Recovery(_)
                | Modal::Verify(_)
                | Modal::New(_)
                | Modal::UserInfo(_)
                | Modal::OwnProfile(_)
                | Modal::Report(_)
                | Modal::Pinned(_)
                | Modal::ReasonConfirm(_)
                | Modal::Sessions(_)
                | Modal::Keys(_)
                | Modal::PollVote(_)
                | Modal::Details(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Saved(_)
                | Modal::Collect(_)
                | Modal::Toast(_) => false,
            };
            if modal_chord {
                return true;
            }
            // Check chord first and use `has_text_focus` (borrows without copying secrets).
            if Self::is_line_edit_chord(code, mods) && self.has_text_focus() {
                return true;
            }
            return Self::is_plain_app_key(code, mods);
        }
        if self.help_open {
            return self.closes_again(key) || Self::is_plain_app_key(code, mods);
        }
        if self.video_open() {
            return matches!(
                (code, mods),
                (KeyCode::Esc | KeyCode::Char('q'), KeyModifiers::NONE)
            ) || self.keymap.lookup(Context::Timeline, key).is_some_and(|a| {
                matches!(a, Action::Save | Action::ToggleHelp | Action::OpenPalette)
                    && a.available_on(self.platform)
            });
        }
        if self.images.viewer_open() {
            return self.viewer_action(key).is_some() || Self::is_plain_app_key(code, mods);
        }
        // Ctrl-C clears a non-empty draft (or reply/edit mode / waiting attachments),
        // and on the terminal shows a quit hint when the draft is empty.
        if (code, mods) == (KeyCode::Char('c'), KeyModifiers::CONTROL) {
            return !self.composer.is_empty()
                || self.compose_mode != ComposeMode::Normal
                || !self.attachments().is_empty()
                || Action::Quit.available_on(self.platform);
        }
        if let Some(action) = self.bound_key(key) {
            return action.available_with_voice(self.platform, self.browser_voice_enabled());
        }
        match self.focus {
            Pane::Composer if Self::is_composer_chord(code, mods) => return true,
            Pane::Sidebar if Self::is_line_edit_chord(code, mods) => return true,
            Pane::Composer | Pane::Sidebar | Pane::Timeline => {}
        }
        Self::is_plain_app_key(code, mods)
    }

    /// Whether `key` does something here because the user said so in `[keys]` (or in the
    /// key editor), and not because the preset does. A shell on a Mac asks: Option with some
    /// letters begins an accent there, which goes before the preset's shortcut in a text field,
    /// but not before the user's own.
    pub fn binds_by_choice(&self, key: KeyEvent) -> bool {
        let covered = self.modal.is_some()
            || self.help_open
            || self.images.viewer_open()
            || self.video_open();
        let context = self.focus_context();
        !covered && self.keymap.is_own(context, key) && self.binds(key)
    }

    fn on_key(&mut self, key: KeyEvent) {
        self.on_key_from(key, KeyFrom::Keys);
    }

    /// `key` as from a keyboard. `from` counts at one step only, the keymap's: there the
    /// key bar's `↵` in the message box follows "Enter on phones".
    fn on_key_from(&mut self, key: KeyEvent, from: KeyFrom) {
        self.dirty = true;
        self.verify.last_key = Some(Instant::now());
        if self.is_held(key) {
            self.asking.stays = true;
            return;
        }
        let before = self.keys_go();
        self.take_key(key, from);
        self.note_asked(key);
        self.note_moved(key, before);
        if key.code == KeyCode::Enter {
            self.note_enter(before.place);
        }
    }

    fn take_key(&mut self, key: KeyEvent, from: KeyFrom) {
        if key.kind == KeyEventKind::Repeat && !self.goes_on(key) {
            self.asking.stays = true;
            return;
        }
        let (code, mods) = keymap::normalize(key);

        if self.is_keybinds_capturing() {
            self.on_keybinds_key(key, code, mods);
            return;
        }

        // Quit and suspend work everywhere, including behind popups (handy for fetching
        // a password from another program).
        if (self.modal.is_some() || self.help_open)
            && let Some(action) = self
                .keymap
                .lookup_popup_global(code, mods)
                .filter(|a| a.available_on(self.platform))
        {
            self.perform_by(key, action);
            return;
        }
        if self.modal.is_some() {
            self.on_modal_key(key, code, mods);
            return;
        }

        let context = self.focus_context();
        if self.help_open {
            if self.closes_again(key) {
                self.close_again();
                return;
            }
            match (code, mods) {
                (KeyCode::Esc | KeyCode::Enter, _)
                | (KeyCode::Char('?' | 'q'), KeyModifiers::NONE) => self.help_open = false,
                _ => {
                    self.help_lines.key(code, mods);
                }
            }
            return;
        }
        if self.video_open() {
            self.on_video_key(code, mods);
            return;
        }
        if self.images.viewer_open() {
            self.on_viewer_key(code, mods);
            return;
        }

        // With no popup open, Esc discards an active recording of the open chat
        // before doing anything else. A take that is already Saving is left to finish.
        if code == KeyCode::Esc && mods == KeyModifiers::NONE && self.discard_active_recording() {
            self.show_toast("The recording was discarded");
            return;
        }

        // Ctrl-C never quits (too easy to hit); it clears the draft instead.
        if (code, mods) == (KeyCode::Char('c'), KeyModifiers::CONTROL) {
            if !self.clear_draft() {
                if Action::Quit.available_on(self.platform) {
                    let quit = self
                        .keymap
                        .label_in(Context::Global, Action::Quit)
                        .or_else(|| self.keymap.label_for(Action::Quit))
                        .unwrap_or("Ctrl-Q");
                    self.show_toast(format!("Press {quit} to quit"));
                }
            } else {
                self.cancel_pending_jump();
            }
            return;
        }

        if self.focus == Pane::Composer && self.complete_key(code, mods) {
            self.cancel_pending_jump();
            return;
        }
        let width = self.composer_view.width;
        // Up goes on from the start of what is selected, and no farther than that if it is in
        // the first row.
        if self.focus == Pane::Composer
            && (code, mods) == (KeyCode::Up, KeyModifiers::NONE)
            && (self.leave_selected(false) || !self.composer.on_first_row(width))
        {
            self.cancel_pending_jump();
            self.composer.up(width);
            self.sync_completion();
            return;
        }
        if self.focus == Pane::Composer && self.attach_key(code, mods) {
            self.cancel_pending_jump();
            return;
        }
        if let Some(mut action) = self.bound_key(key) {
            // The key bar's `↵` is Enter, but where Enter would send from the message box
            // it does what the phone keyboard's Enter does there: a line break, unless
            // "Enter on phones" says send. Everything before this step (a popup, a
            // completion, ...) took it as Enter.
            if from == KeyFrom::BarEnter
                && context == Context::Composer
                && action == Action::Send
                && !self.phone_enter_sends()
            {
                action = Action::Newline;
            }
            if action == Action::Send && self.is_still_down(key) {
                return;
            }
            self.perform_by(key, action);
            return;
        }
        match self.focus {
            Pane::Composer => self.edit_composer(code, mods),
            Pane::Sidebar => {
                let outcome = self.sidebar.filter.handle_key(code, mods, EditKeys::FULL);
                if !matches!(outcome, EditOutcome::Ignored) {
                    self.cancel_pending_jump();
                }
                if outcome.changed() {
                    self.sidebar.filter_active = true;
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            // Unbound keys do nothing here; they are never typed into the draft.
            Pane::Timeline => {}
        }
    }

    /// Empties the draft, with what is attached to it; while an earlier message is
    /// edited, gives up the edit instead. False if there was nothing.
    fn clear_draft(&mut self) -> bool {
        // The draft put aside for the edit comes back as it was, with the files
        // waiting with it (a video being converted, a voice message).
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            self.composer.take();
            self.clear_completion_marks();
            self.cancel_compose();
            return true;
        }
        let waits = self.unseen_draft_in_caption().map(str::to_owned);
        // What is attached goes with the draft.
        let had_files = self.clear_attachments();
        // Also with nothing typed: a reply or an edit that was begun is given up (an
        // edit emptied by hand would otherwise have no way out by this key).
        let composing = self.compose_mode != ComposeMode::Normal;
        if !self.composer.is_empty() || composing {
            // A stored draft that came above it in this very moment was not meant.
            let unseen = self.unseen_draft_in_composer().map(str::to_owned);
            let unseen = unseen.or(waits);
            let marks = self.take_marks_of_unseen(unseen.as_ref().map_or(0, String::len));
            self.composer.take();
            self.clear_completion_marks();
            self.cancel_compose();
            if let Some(draft) = unseen {
                self.composer.set_text(&draft);
                self.complete.marks = marks;
            }
            return true;
        }
        had_files
    }

    /// Types into whatever has the focus: the room filter or the composer.
    pub(crate) fn type_char(&mut self, c: char) {
        match self.focus {
            Pane::Sidebar => {
                self.cancel_pending_jump();
                let mut buf = [0u8; 4];
                if self
                    .sidebar
                    .filter
                    .insert(c.encode_utf8(&mut buf))
                    .changed()
                {
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            Pane::Composer => {
                self.cancel_pending_jump();
                self.composer.insert(c.encode_utf8(&mut [0; 4]));
            }
            Pane::Timeline => {}
        }
    }

    fn edit_composer(&mut self, code: KeyCode, mods: KeyModifiers) {
        let width = self.composer_view.width;
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        let all = self.composer.text().len();
        if self.key_on_selected(code, mods) {
            self.cancel_pending_jump();
            if self.composer.text().len() == all {
                self.sync_completion();
            } else {
                self.allow_text_edit_reopen_completion();
            }
            return;
        }
        // Each key below inserts at the cursor or deletes, never both: the text changed
        // just when its length did. (No copy of it a key; tests compare the text too.)
        let before_len = self.composer.text().len();
        #[cfg(debug_assertions)]
        let before = self.composer.text().to_owned();
        let before_cursor = self.composer.cursor();
        let mut handled = true;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char(c) if !ctrl && !alt => self.type_char(c),
            KeyCode::Char('b') if alt => self.composer.word_left(),
            KeyCode::Char('f') if alt => self.composer.word_right(),
            KeyCode::Char('w') if ctrl => self.composer.delete_word_left(),
            KeyCode::Char('a') if ctrl => self.composer.home(width),
            KeyCode::Char('e') if ctrl => self.composer.end(width),
            KeyCode::Backspace if ctrl || alt => self.composer.delete_word_left(),
            KeyCode::Backspace => self.composer.backspace(),
            KeyCode::Delete => self.composer.delete(),
            KeyCode::Left if ctrl => self.composer.word_left(),
            KeyCode::Right if ctrl => self.composer.word_right(),
            KeyCode::Left => self.composer.left(),
            KeyCode::Right => self.composer.right(),
            KeyCode::Down => self.composer.down(width),
            KeyCode::Home => self.composer.home(width),
            KeyCode::End => self.composer.end(width),
            _ => handled = false,
        }
        if handled {
            self.cancel_pending_jump();
        }
        let changed = self.composer.text().len() != before_len;
        #[cfg(debug_assertions)]
        debug_assert_eq!(changed, self.composer.text() != before);
        if changed {
            self.adjust_marks_for_cursor_edit(before_cursor, before_len);
            self.allow_text_edit_reopen_completion();
        } else {
            self.sync_completion();
        }
    }

    /// Whether `(code, mods)` is a plain typing or navigation key the app itself uses
    /// (excluding unbound system keys like `Insert`, `PrintScreen`, `Pause`, `KeypadBegin`
    /// and function keys).
    fn is_plain_app_key(code: KeyCode, mods: KeyModifiers) -> bool {
        if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        matches!(
            code,
            KeyCode::Char(_)
                | KeyCode::Enter
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Esc
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
        )
    }

    /// Whether `(code, mods)` is a Ctrl/Alt editing chord handled by [`Self::edit_composer`].
    fn is_composer_chord(code: KeyCode, mods: KeyModifiers) -> bool {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('b' | 'f') => alt && !ctrl,
            KeyCode::Char('w' | 'a' | 'e') | KeyCode::Left | KeyCode::Right => ctrl && !alt,
            KeyCode::Backspace => ctrl || alt,
            _ => false,
        }
    }

    /// Whether `(code, mods)` is a Ctrl/Alt editing chord handled by
    /// [`crate::lineedit::LineEdit::handle_key`].
    fn is_line_edit_chord(code: KeyCode, mods: KeyModifiers) -> bool {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('b' | 'f') => alt && !ctrl,
            KeyCode::Char('w' | 'a' | 'e' | 'u' | 'k') | KeyCode::Left | KeyCode::Right => {
                ctrl && !alt
            }
            KeyCode::Backspace => ctrl || alt,
            _ => false,
        }
    }

    fn on_paste(&mut self, raw: &str) {
        self.dirty = true;
        // Single-pass newline normalization into a zeroized buffer so pasted passwords,
        // passphrases, and recovery keys never leave unzeroized copies on the heap.
        let mut text = zeroize::Zeroizing::new(String::with_capacity(raw.len()));
        let mut chars = raw.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                text.push('\n');
            } else {
                text.push(ch);
            }
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        match &mut self.modal {
            Some(Modal::Login(form)) => {
                if let Some(code) = &mut form.code {
                    if let Some(digits) = code.digits_mut() {
                        digits.edit(|field| field.paste(first_line));
                    }
                } else if form.busy.is_none()
                    && let Some(field) = form.field_mut()
                    && field.paste(first_line).changed()
                {
                    form.clear_attempt_error();
                }
                return;
            }
            // Its key went to its field before this (`paste_secret`), or is at work.
            Some(Modal::Recovery(_)) => return,
            Some(Modal::Emoji(picker)) => {
                if picker.query.paste(first_line).changed() {
                    picker.refilter();
                }
                return;
            }
            Some(Modal::Settings(menu)) => {
                if let Some(typed) = &mut menu.editing {
                    typed.paste(first_line);
                }
                return;
            }
            Some(Modal::Verify(popup)) => return popup.still_typed(),
            Some(Modal::Palette(palette)) => {
                if palette.query.paste(first_line).changed() {
                    palette.on_query_changed();
                }
                return;
            }
            Some(Modal::Search(_)) => return self.search_paste(first_line),
            Some(Modal::GlobalSearch(_)) => return self.global_search_paste(first_line),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => {
                return self.on_manage_paste(&text, first_line);
            }
            // A paste is not an answer to a menu or quick-react pill.
            Some(Modal::Menu(_) | Modal::QuickReact(_)) => return,
            Some(Modal::Keybinds(_)) => return,
            Some(Modal::IgnoredUsers(_)) => return self.on_ignored_users_paste(first_line),
            Some(Modal::Report(_)) => return self.on_report_paste(first_line),
            Some(Modal::ReasonConfirm(_)) => return self.on_reason_confirm_paste(first_line),
            Some(Modal::PollForm(_)) => return self.on_poll_form_paste(first_line),
            Some(Modal::PollVote(_)) => return,
            Some(Modal::Stickers(_)) => return self.on_stickers_paste(first_line),
            Some(Modal::Threads(_)) => return self.on_threads_paste(first_line),
            Some(Modal::Keywords(_)) => return self.on_keywords_paste(first_line),
            Some(Modal::Saved(_)) => return self.on_saved_paste(first_line),
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                return self.on_devices_paste(&text, first_line);
            }
            Some(
                Modal::Pinned(_)
                | Modal::Details(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Collect(_)
                | Modal::Gallery(_)
                | Modal::Toast(_),
            ) => {
                return;
            }
            Some(Modal::UserInfo(_)) => return self.on_user_info_paste(first_line),
            Some(Modal::OwnProfile(_)) => return self.on_own_profile_paste(&text, first_line),
            None => {}
        }
        // The picture viewer and the help cover the composer: nothing is pasted
        // (or attached) where it cannot be seen.
        if self.help_open || self.images.viewer_open() || self.video_open() {
            return;
        }
        self.cancel_pending_jump();
        // Files dropped on the terminal arrive as a paste of their paths.
        if self.attach_pasted(&text, first_line) {
            return;
        }
        match self.focus {
            Pane::Sidebar => {
                if self.sidebar.filter.paste(first_line).changed() {
                    self.sidebar.filter_active = true;
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            Pane::Timeline | Pane::Composer => {
                self.set_focus(Pane::Composer);
                self.insert_composer_text(&text);
                self.allow_text_edit_reopen_completion();
            }
        }
    }

    fn on_mouse(&mut self, mouse: MouseEvent) {
        let hit_rect = self.hits.at_rect(mouse.column, mouse.row);
        let hit = hit_rect.map(|(_, id)| id);
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && hit != Some(HitId::Do(Action::RecordVoice))
        {
            self.clear_held_mic();
        }
        if let Some(HitId::KeyBar(key)) = hit
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        {
            if let Some(event) = self.press_bar_key(key) {
                self.on_event(event);
            }
            return;
        }
        if matches!(mouse.kind, MouseEventKind::Down(_)) {
            self.enter_let_go();
        }
        if self.menu_mouse(&mouse, hit) {
            return;
        }
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) && self.clicked_unseen(hit)
        {
            return;
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dirty = true;
                // An open popup covers everything else with its backdrop, so only its
                // own controls can be hit.
                match hit {
                    Some(HitId::PopupEscape) => {
                        if self.modal.is_some() {
                            self.close_modal();
                        } else if self.help_open {
                            self.help_open = false;
                        }
                    }
                    Some(HitId::Backdrop) => {
                        // Dismiss only the topmost overlay (modal -> help -> viewer), so
                        // closing a palette or help opened over the picture viewer leaves
                        // the viewer intact underneath.
                        if self.modal.is_some() {
                            // A stray tap beside Login, Recovery or Verify must not cancel
                            // a login, dismiss the recovery key, decline a running
                            // verification or stop a device that is being added; UserInfo and
                            // OwnProfile ignore a stray tap while waiting for the server,
                            // and RoomInfo right after a button beside it opened it.
                            // Every other popup steps back or closes through the same
                            // `close_modal()` path as Esc.
                            let stray_ignored = matches!(
                                &self.modal,
                                Some(Modal::Login(_) | Modal::Recovery(_) | Modal::Verify(_))
                            ) || matches!(
                                &self.modal,
                                Some(Modal::UserInfo(p)) if p.busy.is_some()
                            ) || matches!(
                                &self.modal,
                                Some(Modal::OwnProfile(p)) if p.busy.is_some()
                            ) || matches!(
                                &self.modal,
                                Some(Modal::RoomInfo(_)) if self.asking.opened_the_window()
                            ) || self.grant_running();
                            if !stray_ignored {
                                self.close_modal();
                            }
                        } else if self.help_open {
                            self.help_open = false;
                        } else if self.video_open() {
                            self.close_video();
                        } else {
                            self.close_viewer();
                        }
                    }
                    Some(HitId::Field(slot)) => match &mut self.modal {
                        Some(Modal::Login(_)) => {
                            self.move_login_focus(|form| form.focus_slot(slot));
                        }
                        Some(Modal::Verify(popup)) => {
                            popup.field_focused = true;
                            popup.focus = None;
                        }
                        Some(Modal::Report(form)) if slot < form.slots() => {
                            form.focus = slot;
                        }
                        Some(Modal::ReasonConfirm(popup))
                            if slot == crate::modal::ReasonConfirmPopup::REASON =>
                        {
                            popup.focus_reason();
                        }
                        _ => {}
                    },
                    Some(HitId::Input(target)) => {
                        let rel_col = hit_rect
                            .map_or(0, |(rect, _)| mouse.column.saturating_sub(rect.x) as usize);
                        self.click_input(target, Some(rel_col));
                    }
                    // The label of a field: the field is focused, its caret stays.
                    Some(HitId::InputLabel(target)) => self.click_input(target, None),
                    Some(HitId::Emoji(index)) => {
                        let keep_open = mouse.modifiers.contains(KeyModifiers::SHIFT);
                        self.pick_emoji(index, keep_open);
                    }
                    Some(HitId::EmojiPackGlobal(sec_idx)) => {
                        self.toggle_emoji_pack_at_section(sec_idx);
                    }
                    // Handled above in `menu_mouse` while a menu or QuickReact is open.
                    Some(HitId::QuickReact(_) | HitId::QuickReactMore) => {}
                    Some(HitId::EmojiCategory(idx)) => {
                        if let Some(Modal::Emoji(picker)) = &mut self.modal
                            && let Some(cat) = crate::emoji::EmojiCategory::ALL.get(idx).copied()
                        {
                            picker.set_category(cat);
                        }
                    }
                    Some(HitId::Setting(index, delta)) => {
                        if let Some(Modal::Settings(menu)) = &mut self.modal
                            && let Some(setting) = Setting::ALL.get(index).copied()
                            && menu.shows(setting)
                        {
                            if menu.selected != index {
                                menu.selected = index;
                                menu.editing = None;
                            }
                            if menu.editing.is_none() {
                                self.change_setting(setting, delta);
                            }
                        }
                    }
                    Some(HitId::Splitter) => self.dragging_splitter = true,
                    Some(HitId::Room(index)) => self.open_room(index),
                    // The room list is out of sight: it follows to the room, out of
                    // a space the room is not in.
                    Some(HitId::BarRoom(index)) => self.show_room(index),
                    Some(HitId::RoomFilter) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Sidebar);
                        self.sidebar.filter_active = true;
                        self.sidebar.filter_opened = true;
                        if let Some((rect, _)) = hit_rect {
                            let rel_col =
                                mouse.column.saturating_sub(rect.x.saturating_add(3)) as usize;
                            self.sidebar.filter.place(rel_col, false);
                        }
                    }
                    Some(HitId::Message(index)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(index) {
                            self.timeline.selected = Some(index);
                        }
                    }
                    Some(HitId::Reaction(msg, reaction)) => {
                        self.cancel_pending_jump();
                        let key = self
                            .messages()
                            .get(msg)
                            .and_then(|m| m.reactions.get(reaction))
                            .map(|r| r.key.clone());
                        if let Some(key) = key {
                            self.toggle_reaction(msg, &key);
                        }
                    }
                    Some(HitId::Link(message, n)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(message) {
                            self.timeline.selected = Some(message);
                        }
                        self.open_link(message, n);
                    }
                    Some(HitId::ComposerText) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Composer);
                        let view = self.composer_view;
                        let row = (mouse.row - view.area.y) as usize + view.first_row;
                        let col = (mouse.column - view.area.x) as usize;
                        self.composer.place(view.width, row, col);
                        self.sync_completion();
                    }
                    Some(HitId::Button(Button::OwnProfile)) => self.open_own_profile(),
                    Some(HitId::Button(button)) => {
                        #[warn(clippy::wildcard_enum_match_arm)]
                        let action = match button {
                            Button::Help => Action::ToggleHelp,
                            Button::Settings => Action::OpenSettings,
                            Button::Theme => Action::CycleTheme,
                            Button::CancelCompose => Action::CancelCompose,
                            Button::JumpToNewest => Action::JumpToNewest,
                            Button::Palette => Action::OpenPalette,
                            Button::OwnProfile => unreachable!(),
                        };
                        self.perform(action);
                    }
                    // The microphone is held, not clicked: its own way in.
                    Some(HitId::Do(Action::RecordVoice)) => self.press_mic(),
                    Some(HitId::Do(action)) => self.perform(action),
                    Some(HitId::Pane(pane)) => {
                        self.cancel_pending_jump();
                        self.set_focus(pane);
                    }
                    Some(HitId::Overlay) | None => {}
                    Some(HitId::Image(index) | HitId::PlayMedia(index)) => self.click_image(index),
                    Some(HitId::NoteButton(index, kind)) => self.click_note(index, kind),
                    Some(HitId::ReplyQuote(index)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(index) {
                            self.timeline.selected = Some(index);
                        }
                        self.jump_to_reply(index);
                    }
                    Some(HitId::Thread(index)) => self.open_thread(index),
                    Some(HitId::CopyCode(message, block)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(message) {
                            self.timeline.selected = Some(message);
                        }
                        self.copy_code_block(message, block);
                    }
                    Some(HitId::Attachment(index)) => {
                        self.cancel_pending_jump();
                        self.remove_attachment(index);
                    }
                    Some(HitId::AttachmentPlay(index)) => {
                        self.cancel_pending_jump();
                        self.play_voice_note_at(index);
                    }
                    Some(HitId::Palette(index)) => self.run_palette_at(index),
                    Some(HitId::GlobalSearch(index)) => self.activate_global_search(index),
                    Some(HitId::Complete(index)) => {
                        self.cancel_pending_jump();
                        self.accept_completion(Some(index));
                    }
                    // Handled by `menu_mouse` above.
                    Some(HitId::Menu(_)) => {}
                    Some(HitId::KeybindRow(index)) => self.click_keybind_row(index),
                    Some(HitId::KeybindBtn(button)) => self.click_keybind_button(button),
                    Some(HitId::IgnoredRow(index)) => self.click_ignored_user(index),
                    Some(HitId::IgnoredUnignore(index)) => self.unignore_at(index),
                    Some(HitId::ReportIgnoreToggle) => {
                        if let Some(Modal::Report(form)) = &mut self.modal {
                            if let Some(slot) = form.toggle_slot() {
                                form.focus = slot;
                            }
                            form.flip_ignore();
                        }
                    }
                    Some(HitId::ReportSubmit) => self.submit_report(),
                    Some(HitId::UserSearchRow(index)) => self.pick_user_search(index),
                    Some(HitId::UserSearchInfo(index)) => self.open_user_info_from_search(index),
                    Some(HitId::Sender(index)) => self.open_user_info_from_sender(index),
                    Some(HitId::UserInfoRow(index)) => self.click_user_info_row(index),
                    Some(HitId::UserInfoCopy) => self.copy_user_info_id(),
                    Some(HitId::UserInfoBanSubmit) => self.person_reason_given(),
                    Some(HitId::UserInfoRoleOption(index)) => self.person_role_picked(index),
                    Some(HitId::OwnProfileSlot(slot)) => self.click_own_profile_slot(slot),
                    Some(HitId::PinnedRow(index)) => self.activate_pinned_at(index),
                    Some(HitId::PinnedUnpin(index)) => self.unpin_pinned_at(index),
                    Some(HitId::ReasonConfirmBtn(true)) => self.submit_reason_confirm(),
                    Some(HitId::ReasonConfirmBtn(false)) => self.modal = None,
                    Some(HitId::Toast) => self.click_forward_toast(),
                    Some(HitId::ToastDetails) => {
                        if let Some((text, _)) = &self.toast
                            && !self.recovery_key_shown()
                        {
                            self.composer.set_selection(None);
                            let text = text.clone();
                            self.bump_modal_gen();
                            self.modal = Some(Modal::Toast(crate::modal::ToastPopup::new(text)));
                            self.dirty = true;
                        }
                    }
                    Some(HitId::PollAnswer(msg, ans)) => self.click_timeline_poll_answer(msg, ans),
                    Some(HitId::PollFormSlot(slot)) => self.click_poll_form_slot(slot),
                    Some(HitId::PollFormRemove(idx)) => self.remove_poll_answer(idx),
                    Some(HitId::PollFormMaxStep(delta)) => self.step_poll_max(delta),
                    Some(HitId::PollVoteAnswer(idx)) => self.click_poll_vote_answer(idx),
                    Some(HitId::PollVoteBtn(true)) => self.submit_poll_vote(),
                    Some(HitId::PollVoteBtn(false)) => self.modal = None,
                    Some(HitId::StickerRow(index)) => self.send_sticker_at(index),
                    Some(HitId::StickerPackGlobal) => self.toggle_selected_sticker_pack_global(),
                    Some(HitId::DetailsFlip) => self.flip_details(),
                    Some(HitId::DetailsCopy) => self.copy_details(),
                    Some(HitId::DoctorCopy) => self.copy_doctor(),
                    Some(HitId::CrashNoteView) => self.open_crash_note(),
                    Some(HitId::CrashNoteCopy) => self.copy_crash_note(),
                    Some(HitId::CrashNoteHide) => self.hide_crash_pill(),
                    Some(HitId::CrashNoteClear) => self.clear_crash_note(),
                    Some(HitId::PasteText) => {
                        if self.current_paste_target().is_none() {
                            match &mut self.modal {
                                Some(Modal::Login(form))
                                    if form.busy.is_none()
                                        && !matches!(
                                            &form.reauth,
                                            Some(r) if r.kind == crate::matrix::ReauthKind::Browser
                                        ) =>
                                {
                                    self.move_login_focus(|form| form.focus_slot(2));
                                    self.dirty = true;
                                }
                                Some(Modal::Verify(popup)) if popup.has_field(&self.verify) => {
                                    popup.field_focused = true;
                                    self.dirty = true;
                                }
                                _ => {}
                            }
                        }
                        self.request_clipboard_paste();
                    }
                    Some(HitId::Collect(what)) => self.collect_click(what),
                    Some(HitId::ThreadRow(index)) => self.activate_thread_row(index),
                    Some(HitId::ThreadsMore) => self.click_threads_more(),
                    Some(HitId::ThreadsMine) => self.toggle_threads_mine(),
                    Some(HitId::GalleryRow(index)) => self.click_gallery_row(index),
                    Some(HitId::GalleryMore) => self.walk_gallery_on(),
                    Some(HitId::ViewerStep(older)) => self.step_viewer(older),
                    Some(HitId::ViewerPlay) => self.play_gallery_video(),
                    Some(HitId::KeywordRow(index)) => self.click_keyword_row(index),
                    Some(HitId::KeywordRemove(index)) => self.remove_keyword(Some(index)),
                    Some(HitId::SavedRow(index)) => self.activate_saved(Some(index)),
                    Some(HitId::SavedRemind(index)) => self.open_saved_form(Some(index)),
                    Some(HitId::SavedRemove(index)) => self.remove_saved(Some(index)),
                    Some(HitId::ReminderChoice(row)) => self.click_reminder_choice(row),
                    Some(HitId::ReminderDue) => self.click_due_reminder(),
                    Some(HitId::StatusMentions) => self.open_mention_room(),
                    Some(HitId::StatusPlayback) => self.click_status_playback(),
                    Some(HitId::AudioSpeed) => self.perform(Action::PlaybackSpeed),
                    Some(HitId::StatusRecording) => self.stop_recording(),
                    Some(HitId::StatusUpload) => self.click_status_upload(),
                    Some(HitId::UpdateReload) => self.apply_update(),
                    Some(HitId::WorkerRestart) => self.perform(Action::RestartWorker),
                    // Between two marks: neither of them, and not the row.
                    Some(HitId::SavedGap | HitId::KeyBar(_)) => {}
                    Some(HitId::ComposerSend) => {
                        if self.composer_send_available() {
                            self.key_bar_latch.clear_latched();
                            self.on_shell(crate::input::ShellCommand::SendComposer);
                        }
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging_splitter => {
                let width = (mouse.column + 1).saturating_sub(self.screen.x);
                self.sidebar.width = width.clamp(SIDEBAR_MIN, max_sidebar(self.screen.width));
                self.dirty = true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.release_mic();
                if std::mem::take(&mut self.dragging_splitter) {
                    self.save_setting("sidebar_width", self.sidebar.width as i64);
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.scroll_at(
                    mouse.column,
                    mouse.row,
                    ScrollAmount::Notch {
                        up: mouse.kind == MouseEventKind::ScrollUp,
                    },
                );
            }
            _ => {}
        }
    }

    /// The text of the open window, where that is all it scrolls.
    fn modal_text(&mut self) -> Option<&mut crate::scroll::Text> {
        match &mut self.modal {
            Some(Modal::Details(popup)) => Some(&mut popup.lines),
            Some(Modal::Doctor(popup)) => Some(&mut popup.lines),
            Some(Modal::CrashNote(popup)) => Some(&mut popup.lines),
            Some(Modal::Collect(collect::Popup::CatchUp(popup))) => Some(&mut popup.lines),
            Some(Modal::Toast(popup)) => Some(&mut popup.lines),
            _ => None,
        }
    }

    /// Unified vertical scroll dispatch shared by terminal wheel notches
    /// ([`MouseEventKind::ScrollUp`] / [`MouseEventKind::ScrollDown`]) and exact browser
    /// line-counted scrolls ([`InputEvent::Scroll`]).
    fn scroll_at(&mut self, column: u16, row: u16, amount: ScrollAmount) {
        if matches!(amount, ScrollAmount::Lines(0)) {
            return;
        }
        let up = amount.is_up();
        if self.wheel_in_window(amount) {
            self.dirty = true;
            return;
        }
        // In the find bar the wheel goes from match to match, wherever the pointer
        // is: the bar owns the keyboard in the same way.
        if matches!(self.modal, Some(Modal::Search(_))) {
            self.search_step(up);
            self.dirty = true;
            return;
        }
        if self.help_open && self.modal.is_none() {
            self.help_lines.wheel(amount.delta(2));
            self.dirty = true;
            return;
        }
        if !self.help_open
            && self.modal.is_none()
            && !self.images.viewer_open()
            && !self.video_open()
        {
            // The wheel scrolls what is under the pointer, wherever the focus is.
            match self.hits.pane_at(column, row) {
                Some(Pane::Timeline) => {
                    let step = amount.abs_lines(WHEEL_LINES);
                    self.cancel_pending_jump();
                    self.timeline.older_armed |= up;
                    self.timeline.newer_armed |= !up;
                    self.timeline.scroll = if up {
                        self.timeline.scroll.saturating_add(step)
                    } else {
                        self.timeline.scroll.saturating_sub(step)
                    };
                    self.dirty = true;
                }
                Some(Pane::Sidebar) => {
                    // A room at a time on a wheel notch, also when rooms take two lines.
                    let notch = if self.room_previews { 2 } else { 1 };
                    let step = amount.abs_lines(notch);
                    self.cancel_pending_jump();
                    self.sidebar.scroll = if up {
                        self.sidebar.scroll.saturating_sub(step)
                    } else {
                        self.sidebar.scroll.saturating_add(step)
                    };
                    self.dirty = true;
                }
                _ => {}
            }
        }
    }

    /// A click on a text field: its value (`rel_col` is the column in it, where the caret
    /// goes) or its label (`None`: the field is focused, the caret stays).
    fn click_input(&mut self, target: InputTarget, rel_col: Option<usize>) {
        match target {
            InputTarget::Devices(slot) => self.click_devices_field(slot, rel_col),
            InputTarget::Keyword => self.click_keywords_input(rel_col),
            InputTarget::Reminder => self.click_saved_input(rel_col),
            InputTarget::Login(slot) => {
                self.move_login_focus(|form| form.focus_slot(slot));
                if let Some(Modal::Login(form)) = &mut self.modal
                    && form.busy.is_none()
                    && let Some(field) = form.field_at_mut(slot)
                {
                    field.place_at(rel_col, slot == 2);
                }
            }
            InputTarget::Recovery => {
                if let Some(Modal::Recovery(form)) = &mut self.modal
                    && !form.busy
                {
                    form.key.place_at(rel_col, false);
                }
            }
            InputTarget::DownloadDir => {
                if let Some(Modal::Settings(menu)) = &mut self.modal
                    && let Some(text) = &mut menu.editing
                {
                    text.place_at(rel_col, false);
                }
            }
            InputTarget::EmojiQuery => {
                if let Some(Modal::Emoji(picker)) = &mut self.modal {
                    picker.query.place_at(rel_col, false);
                    picker.goal = None;
                }
            }
            InputTarget::PaletteQuery => {
                if let Some(Modal::Palette(palette)) = &mut self.modal {
                    palette.query.place_at(rel_col, false);
                }
            }
            InputTarget::SearchQuery => {
                if let Some(Modal::Search(bar)) = &mut self.modal {
                    bar.query.place_at(rel_col, false);
                }
            }
            InputTarget::GlobalSearchQuery => {
                if let Some(Modal::GlobalSearch(search)) = &mut self.modal {
                    search.query.place_at(rel_col, false);
                }
            }
            InputTarget::NewField(slot) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && (popup.busy.is_none() || slot == crate::manage::NewPopup::MESSAGE)
                {
                    if slot < popup.slots() {
                        popup.focus = slot;
                    }
                    if let Some(field) = popup.field_at_mut(slot) {
                        field.place_at(rel_col, false);
                    }
                }
            }
            InputTarget::InfoEdit(row) => {
                if let Some(Modal::RoomInfo(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && let Some((typed_in, text)) = popup.on_top.field_mut()
                    && typed_in == row
                {
                    text.place_at(rel_col, false);
                }
            }
            InputTarget::InfoFilter => {
                if let Some(Modal::RoomInfo(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && popup.on_top.leaves_the_rows()
                {
                    popup.filter.place_at(rel_col, false);
                    popup.clear_subprompts();
                    self.asking.withdraw();
                    // Keep the Members filter header in view if the viewport shrinks
                    // (e.g. a phone soft keyboard opening after tapping the filter).
                    if !matches!(popup.current(), Some(crate::manage::InfoRow::Member(_)))
                        && let Some(first) = popup
                            .rows()
                            .into_iter()
                            .find(|r| matches!(r, crate::manage::InfoRow::Member(_)))
                    {
                        popup.select(first);
                    }
                }
            }
            InputTarget::BanReason => match &mut self.modal {
                Some(Modal::RoomInfo(popup)) => {
                    if let Some(prompt) = popup.on_top.reason_mut() {
                        prompt.reason.place_at(rel_col, false);
                    }
                }
                Some(Modal::UserInfo(popup)) => {
                    if let Some(prompt) = popup.on_top.reason_mut() {
                        prompt.reason.place_at(rel_col, false);
                    }
                }
                _ => {}
            },
            InputTarget::VerifyPassword => {
                if let Some(Modal::Verify(popup)) = &mut self.modal
                    && popup.has_field(&self.verify)
                    && let Some(password) = &mut popup.password
                {
                    popup.field_focused = true;
                    popup.focus = None;
                    password.place_at(rel_col, true);
                }
            }
            InputTarget::IgnoredFilter => {
                if let Some(Modal::IgnoredUsers(popup)) = &mut self.modal {
                    popup.filter.place_at(rel_col, false);
                }
            }
            InputTarget::StickerFilter => {
                if let Some(Modal::Stickers(picker)) = &mut self.modal {
                    picker.filter.place_at(rel_col, false);
                }
            }
            InputTarget::ThreadsFilter => self.click_threads_filter(rel_col),
            InputTarget::ReportReason => {
                if let Some(Modal::Report(form)) = &mut self.modal {
                    form.focus = ReportForm::REASON;
                    form.reason.place_at(rel_col, false);
                }
            }
            InputTarget::PollQuestion => {
                if let Some(Modal::PollForm(form)) = &mut self.modal {
                    form.focus = 0;
                    form.question.place_at(rel_col, false);
                }
            }
            InputTarget::PollAnswer(i) => {
                if let Some(Modal::PollForm(form)) = &mut self.modal
                    && i < form.answers.len()
                {
                    form.focus = 1 + i;
                    form.answers[i].place_at(rel_col, false);
                }
            }
            InputTarget::ReasonConfirm => {
                if let Some(Modal::ReasonConfirm(popup)) = &mut self.modal {
                    popup.focus_reason();
                    popup.reason.place_at(rel_col, false);
                }
            }
            InputTarget::OwnProfileName => {
                if let Some(Modal::OwnProfile(popup)) = &mut self.modal
                    && popup.busy.is_none()
                {
                    popup.set_focus(crate::people::OwnProfilePopup::NAME_INPUT);
                    popup.display_name.place_at(rel_col, false);
                }
            }
            InputTarget::OwnProfileAvatar => {
                if let Some(Modal::OwnProfile(popup)) = &mut self.modal
                    && popup.busy.is_none()
                {
                    popup.set_focus(crate::people::OwnProfilePopup::AVATAR_PATH);
                    popup.avatar_path.place_at(rel_col, false);
                    // In the browser the field is the file picker's.
                    if self.platform.is_browser() {
                        self.pick_files(true, false);
                    }
                }
            }
            InputTarget::RoomSettingEncrypt => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(crate::manage::SettingSubview::EncryptConfirm {
                        confirm,
                        focus,
                        ..
                    }) = info.on_top.page_mut()
                {
                    *focus = 0;
                    confirm.place_at(rel_col, false);
                }
            }
            InputTarget::RoomSettingAvatar => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(crate::manage::SettingSubview::Picture { path, focus, .. }) =
                        info.on_top.page_mut()
                {
                    *focus = 0;
                    path.place_at(rel_col, false);
                    // In the browser the field is the file picker's.
                    if self.platform.is_browser() {
                        self.pick_files(true, false);
                    }
                }
            }
            InputTarget::RoomSettingAlias => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(crate::manage::SettingSubview::Addresses { input, focus, .. }) =
                        info.on_top.page_mut()
                {
                    *focus = 0;
                    input.place_at(rel_col, false);
                }
            }
        }
    }

    pub fn on_tick(&mut self) {
        self.by_itself(Self::tick);
    }

    fn tick(&mut self) {
        // The browser has its own (page shown again, back online).
        if !self.platform.is_browser() {
            self.clock_tick(Instant::now(), crate::time::SystemTime::now());
        }
        self.date_tick();
        self.tick_fs_queries();
        self.older_retry_tick(crate::time::Instant::now());
        self.verify_tick();
        self.tell_later_tick();
        self.waited_tick();
        self.queued_tick();
        self.made_chat_tick();
        // Also after a window closed by itself (`on_event` sees the others close).
        self.gallery_back();
        self.end_lost_gallery_walk();
        self.resume_timeline_viewer();
        self.maybe_open_startup_target();
        self.recovery_prompt_tick();
        self.recovery_tick();
        self.devices_watch();
        self.keywords_watch();
        self.identity_watch();
        self.saved_tick(saved::TEXT_WAIT);
        self.tick_global_search();
        self.release_count_notices(COUNT_NOTICE_WAIT);
        self.hear_late_drafts();
        self.save_idle_draft(drafts::IDLE);
        self.edits_tick();
        self.first_room_tick();
        self.settle_unread_line();
        self.code_colours_tick();
        let over = self.toast.as_ref().is_some_and(|(text, since)| {
            let long = self.toast_truncated || crate::text::width(text) > TOAST_SHORT;
            since.elapsed() >= if long { TOAST_LONG_TIME } else { TOAST_TIME }
        });
        if over {
            self.toast = None;
            self.toast_truncated = false;
            self.toast_room = None;
            self.dirty = true;
        }
        if self.images.tick() {
            self.dirty = true;
        }
        self.audio_tick();
        self.video_tick();
        self.recording_tick();
        self.hide_left_replaced();
    }

    /// The terminal asks the worker to see to the sync when the clocks say the machine
    /// slept (the wall clock went on, the monotonic one stood still, and with it every
    /// timer of the worker, its watchdog's too) or the app was stopped (Ctrl-Z): both went
    /// on, but no tick came for long. A wall clock set back says nothing.
    fn clock_tick(&mut self, mono: Instant, wall: crate::time::SystemTime) {
        let Some((last_mono, last_wall)) = self.clock_seen.replace((mono, wall)) else {
            return;
        };
        let mono_gap = mono.saturating_duration_since(last_mono);
        let wall_gap = wall.duration_since(last_wall).unwrap_or_default();
        let woke = mono_gap >= CLOCK_JUMP || wall_gap.saturating_sub(mono_gap) >= CLOCK_JUMP;
        // A worker stopped or starting again has no sync to see to (nor has the demo).
        if woke && !self.platform.is_browser() && !self.logged_out && self.worker_live() {
            tracing::info!("the clock jumped: seeing to the sync");
            self.nudge_sync();
        }
    }

    /// Older history that could not be loaded is asked for again once its pause is over
    /// (if it is still on screen and the view is not full; in a full one scrolling up
    /// asks, and the note stays until then): the view may fill itself once more.
    fn older_retry_tick(&mut self, now: crate::time::Instant) {
        let view = &mut self.timeline;
        if let Some(at) = view.older_failed
            && !view.view_full
            && now.saturating_duration_since(at) >= older_retry_pause(view.older_failures)
        {
            view.older_failed = None;
            view.auto_fill_failed = false;
            self.dirty = true;
        }
    }

    /// What the dates beside the times and the day lines are laid out with.
    pub(crate) fn dates(&self) -> crate::dates::Dates {
        crate::dates::Dates {
            style: self.date_style,
            today: self.today,
        }
    }

    /// A new day on the clock: the dates and day lines are laid out again with it, so
    /// that yesterday's messages say so without a restart or a new message.
    fn date_tick(&mut self) {
        let today = self.date_clock.today();
        if today != self.today {
            self.today = today;
            self.dirty = true;
        }
    }
}

const PATH_OPTIONS_SHOWN: usize = 6;

/// Away from the terminal window this long, the sync is seen to when it comes back
/// (`MatrixCmd::NudgeSyncAfterFocus`: started again if no answer came for longer than a
/// long poll).
const AWAY_NUDGE: Duration = Duration::from_secs(30);
/// Ticks come four times a second; one that comes this much later, by either clock,
/// follows a sleep of the machine or a stop of the app.
const CLOCK_JUMP: Duration = Duration::from_secs(30);

/// How long after the `failures`th failure in a row older history is asked for again by
/// itself: 5 s, 15 s, 45 s, then a minute each time.
fn older_retry_pause(failures: u8) -> Duration {
    const FIRST: Duration = Duration::from_secs(5);
    const LONGEST: Duration = Duration::from_secs(60);
    let steps = u32::from(failures.saturating_sub(1)).min(8);
    FIRST
        .saturating_mul(3u32.saturating_pow(steps))
        .min(LONGEST)
}

/// Formats up to [`PATH_OPTIONS_SHOWN`] file completion candidates for a notice or toast.
pub(super) fn format_completion_options(options: &[String]) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    let shown = options.len().min(PATH_OPTIONS_SHOWN);
    let mut choices = options[..shown].join("  ");
    if options.len() > shown {
        choices.push_str(&format!("  … and {} more", options.len() - shown));
    }
    Some(choices)
}

/// Validates a typed or dropped path as a single supported image within the server limit,
/// from the picture's start only ([`crate::upload::avatar_header_check`]): the whole is
/// read and decoded once, by the Matrix worker when it is sent, under that read's own
/// progress bounds. Calls `on_open_ok` with the file once it is open and its metadata
/// read, so the caller can switch from the short open/stat bound to the one for reading,
/// and knows which of the paths the text may name is the one being read.
pub(super) fn validate_avatar_path_with_hooks(
    raw: &str,
    limit: Option<u64>,
    on_open_ok: impl FnOnce(&std::path::Path),
    on_touch_path: &dyn Fn(&std::path::Path),
) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter an image file path first.".to_owned());
    }
    let files = crate::upload::command_files_with_hook(raw, on_touch_path)?;
    // One file, which a command names by its path.
    let [
        crate::upload::Chosen {
            source: crate::files::Source::Path(path),
            ..
        },
    ] = files.as_slice()
    else {
        return Err("Choose a single image file.".to_owned());
    };
    crate::upload::avatar_header_check(path, limit, || on_open_ok(path))?;
    Ok(path.clone())
}

/// A picture on disk as an avatar must be: one this app can read, within the server's
/// limit.
fn avatar_file_check(path: &std::path::Path, limit: Option<u64>) -> Result<(), String> {
    // Only looked at: the worker removes its metadata, or refuses it, when it goes.
    let keep = crate::picture_metadata::Metadata::Keep;
    let prepared =
        crate::upload::prepare(path, keep, limit).map_err(crate::upload::NotReady::told)?;
    if prepared.picture.is_none() || !prepared.mime.starts_with("image/") {
        return Err(format!("{} is not a supported image", prepared.name));
    }
    Ok(())
}

/// Checks a picked avatar (in the browser: bytes) as [`validate_avatar_path`] checks a
/// typed path: a picture this app can read, by its content, within the server's limit.
/// The file picker's `accept` and the type the file came with are no check.
pub(super) fn validate_avatar_source(
    source: &crate::files::Source,
    limit: Option<u64>,
) -> Result<(), String> {
    match source {
        crate::files::Source::Path(path) => avatar_file_check(path, limit),
        crate::files::Source::Bytes { name, data, .. } => {
            crate::upload::avatar_type(&crate::upload::bytes_name(name), data, limit).map(|_| ())
        }
        crate::files::Source::Picked(file) => Err(crate::upload::too_large_for_a_picture(file)),
    }
}

/// The theme to use in `scheme`: the one paired with it if configured, else `base`, but
/// `rat-dark` turns into `rat-light` in light mode unless a light theme is named.
fn desired_theme_for(
    scheme: ColorScheme,
    dark: Option<&str>,
    light: Option<&str>,
    base: &str,
) -> String {
    let paired = match scheme {
        ColorScheme::Dark => dark,
        ColorScheme::Light => light,
    };
    let default_light_partner =
        (scheme == ColorScheme::Light && light.is_none() && base == DEFAULT_THEME)
            .then_some(DEFAULT_LIGHT_THEME);
    paired.or(default_light_partner).unwrap_or(base).to_owned()
}

/// Leaves `theme` the colours that can be shown: all of them with `truecolor`, none with
/// `no_color`.
fn only_shown_colors(theme: &mut Theme, truecolor: bool, no_color: bool) {
    if !truecolor {
        theme.downgrade_to_256();
    }
    if no_color {
        theme.strip_colors();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::RecoveryForm;
    use crate::platform::Platform;
    use crate::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn test_probes() -> Box<dyn Probes> {
        Box::new(crate::probes::TestProbes::default())
    }

    /// Files, with the user's themes in `dir`.
    fn themes_in(dir: PathBuf) -> Box<dyn Storage> {
        Box::new(crate::storage::FsStorage::default().with_themes(dir))
    }

    /// Only a logout the user asked for takes the saved messages along (when it is
    /// confirmed, and again once the worker says it is done); the kept notes go
    /// whenever a login is needed, and a soft logout keeps both for the same
    /// account's return.
    #[test]
    fn a_logout_takes_what_the_account_kept_and_an_ended_session_keeps_the_saved_list() {
        use crate::storage::MemStorage;
        let storage = MemStorage::default();
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(storage.clone()),
            test_probes(),
            Some(handle),
            ColorScheme::Dark,
        );
        app.bookmarks.stored = true;
        app.keep_notes_stored(PathBuf::new());
        app.notes.keep = true;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        // The account's list, something set aside of it, recent emoji, and kept notes.
        storage.put(
            &Key::Saved,
            br#"{"version":1,"owner":"@me:example.org","items":[]}"#,
        );
        storage
            .set_aside(&Key::Saved, "damaged", crate::storage::Aside::Copy)
            .unwrap();
        storage.put(
            &Key::RecentEmoji,
            r#"{"version":1,"owner":"@me:example.org","entries":[{"kind":"unicode","emoji":"🚀"}]}"#
                .as_bytes(),
        );
        storage.put(&Key::Notes, b"{}");
        storage.put(&Key::Config, b"");

        // A soft logout keeps saved, recent emoji, and notes.
        app.on_matrix(MatrixEvent::NeedReauth {
            target: crate::matrix::ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@me:example.org".into(),
                device_id: "DEV1".into(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        assert_eq!(
            storage.names(),
            ["config", "notes", "recent_emoji", "saved", "saved.damaged"]
        );
        // A session the server ended (or a restore that failed): the notes go, while
        // saved messages and recent emoji stay for the same account's next login (and are
        // cleared from memory).
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(
            storage.names(),
            ["config", "recent_emoji", "saved", "saved.damaged"]
        );
        assert!(app.recent_emoji.entries().is_empty());

        // Logging out, asked twice: all account files go the moment the user confirms
        // (the app may be closed before the worker is done), and what was written
        // meanwhile goes once the worker has removed the session.
        app.modal = None;
        storage.put(&Key::Notes, b"{}");
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        assert_eq!(
            app.recent_emoji.entries(),
            &[crate::emoji::RecentEntry::Unicode {
                emoji: "🚀".to_owned(),
            }]
        );
        let _ = commands_sent(&mut commands);
        app.on_event(key(KeyCode::F(2)));
        app.on_event(key(KeyCode::Up));
        app.change_setting(Setting::Logout, 0);
        let _ = commands_sent(&mut commands);
        app.is_seen();
        app.change_setting(Setting::Logout, 0);
        assert_eq!(commands_sent(&mut commands), ["Logout"]);
        assert_eq!(storage.names(), ["config"]);
        assert!(app.recent_emoji.entries().is_empty());
        storage.put(&Key::Saved, b"{}");
        storage.put(&Key::RecentEmoji, b"{}");
        storage.put(&Key::Notes, b"{}");
        app.on_matrix(MatrixEvent::LoggedOut);
        assert_eq!(storage.names(), ["config"]);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(storage.names(), ["config"]);
        assert_eq!(MatrixEvent::LoggedOut.describe(), "LoggedOut");
    }

    #[test]
    fn recent_emoji_loads_at_login_drops_other_account_and_steps_categories_in_both_flows() {
        use crate::emoji::{EmojiCategory, RecentEmoji, RecentEntry};
        use crate::storage::MemStorage;

        let storage = MemStorage::default();
        let mut alice_saved = RecentEmoji::for_owner("@alice:example.org");
        alice_saved.record_unicode("🐙");
        alice_saved.save(&storage);

        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(storage.clone()),
            test_probes(),
            None,
            ColorScheme::Dark,
        );
        app.bookmarks.stored = true;
        // Before login, nothing is loaded into memory.
        assert!(app.recent_emoji.entries().is_empty());

        // Login as Alice loads Alice's stored recent emoji.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        assert_eq!(
            app.recent_emoji.entries(),
            &[RecentEntry::Unicode {
                emoji: "🐙".to_owned(),
            }]
        );

        // Session ends without logging out, then Bob logs into the same profile:
        // Alice's recent emoji are dropped, never shown to Bob.
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(app.recent_emoji.entries().is_empty());
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@bob:example.org".into(),
        });
        assert!(app.recent_emoji.entries().is_empty());

        // Category chords (Alt-←/→ and Shift-←/→) work in both composer and reaction flows.
        let alt_left = InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        let alt_right = InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        let shift_left = InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        let shift_right = InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));

        // Composer flow (no custom packs, no recent yet -> starts at SmileysAndEmotion, wraps Flags <-> Smileys).
        app.rooms = demo_rooms();
        app.perform(Action::OpenEmoji);
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.react_to.is_none() && p.category == EmojiCategory::SmileysAndEmotion
        ));
        app.on_event(alt_right.clone());
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::PeopleAndBody
        ));
        app.on_event(shift_right.clone());
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::AnimalsAndNature
        ));
        app.on_event(shift_left.clone());
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::PeopleAndBody
        ));
        app.on_event(alt_left.clone());
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
        ));
        app.on_event(alt_left.clone());
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::Flags
        ));
        // Picking from composer saves Bob's own recent list (overwriting Alice's file).
        app.on_event(key(KeyCode::Enter));
        let bob_reloaded = RecentEmoji::load(&storage, "@bob:example.org");
        assert_eq!(bob_reloaded.entries().len(), 1);
        assert!(
            RecentEmoji::load(&storage, "@alice:example.org")
                .entries()
                .is_empty()
        );

        // Reaction flow: `r` opens QuickReact; `+` morphs into full picker (with Recent first).
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.perform(Action::React);
        assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
        app.on_event(key(KeyCode::Char('+')));
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.react_to.is_some() && p.category == EmojiCategory::Recent
        ));
        app.on_event(shift_right);
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
        ));
        app.on_event(alt_left);
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::Recent
        ));
        app.on_event(shift_left);
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::Flags
        ));
        app.on_event(alt_right);
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::Recent
        ));
    }

    /// What the app keeps (settings, themes, notes, saved messages) it reads and
    /// writes through its storage alone: one without files does as well.
    #[test]
    fn what_the_app_keeps_goes_through_its_storage() {
        use crate::storage::MemStorage;
        let storage = MemStorage::default();
        storage.put(&Key::Theme("mine".into()), b"[palette]\n");
        storage.put(&Key::Notes, b"kept from before");
        storage.put(
            &Key::Saved,
            br#"{"version":1,"owner":"@someone:example.org","items":[]}"#,
        );
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(storage.clone()),
            test_probes(),
            None,
            ColorScheme::Dark,
        );
        assert!(app.theme_names.contains(&"mine".to_owned()));
        app.set_theme("mine");
        assert_eq!(app.theme.name, "mine");

        // As in the demo: settings change, nothing is written.
        app.change_setting(Setting::Mouse, 0);
        assert!(!storage.exists(&Key::Config));
        app.config_stored = true;
        app.change_setting(Setting::Mouse, 0);
        let config = String::from_utf8(storage.read(&Key::Config).unwrap().unwrap()).unwrap();
        assert!(config.contains("mouse = "), "{config}");
        app.apply_theme("mine".to_owned());
        assert_eq!(Config::load_from(&storage).unwrap().theme, "mine");

        // `keep_notes` is off: what was kept goes.
        app.keep_notes_stored(PathBuf::new());
        assert!(!storage.exists(&Key::Notes));
        // Another account's list is set aside, not shown.
        app.bookmarks.stored = true;
        app.load_saved("@me:example.org");
        assert!(app.toast.as_ref().unwrap().0.contains("another account"));
        assert_eq!(
            storage.names(),
            ["config", "saved.other-account", "theme/mine"]
        );
    }

    /// A theme that cannot be read at start leaves the default one, which is brought down
    /// to the 256-colour palette where the terminal shows no more, as a loaded one is.
    #[test]
    fn the_default_theme_kept_at_start_is_brought_down_to_256_colours() {
        use crate::theme::Role;
        use ratatui::style::Color;
        let rgb = |theme: &Theme| {
            Role::ALL.iter().any(|&role| {
                let style = theme.style(role);
                matches!(style.fg, Some(Color::Rgb(..))) || matches!(style.bg, Some(Color::Rgb(..)))
            })
        };
        assert!(rgb(&Theme::builtin(DEFAULT_THEME).unwrap()));
        let config = Config {
            theme: "not-there".into(),
            ..Config::default()
        };
        let app = App::new_in_scheme(
            &config,
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes {
                truecolor: Some(false),
                no_color: Some(false),
                ..Default::default()
            }),
            None,
            ColorScheme::Dark,
        );
        assert_eq!(app.theme.name, DEFAULT_THEME);
        assert!(app.toast.as_ref().unwrap().0.contains("not-there"));
        assert!(!rgb(&app.theme));
    }

    /// The machine is asked what it has at start, and again for the one thing a
    /// setting changes (or an action needs), never looked at by the app itself; where
    /// nothing is there, the settings say so.
    #[test]
    fn the_machine_is_asked_through_the_probes_at_start_and_when_a_setting_changes() {
        let probes = crate::probes::Asked::default();
        let asked = std::rc::Rc::clone(&probes.asked);
        let take = || std::mem::take(&mut *asked.borrow_mut());
        let config = Config::default();
        let mut app = App::new_in_scheme(
            &config,
            Box::new(crate::storage::MemStorage::default()),
            Box::new(probes),
            None,
            ColorScheme::Dark,
        );
        let mut at_start = take();
        at_start.sort_unstable();
        assert_eq!(
            at_start,
            [
                "no_color",
                "notify_auto",
                "player",
                "recorder",
                "ssh",
                "summary",
                "transcriber",
                "translator",
                "truecolor"
            ]
        );
        assert_eq!(app.setting_value(Setting::AudioPlayer), "auto: none found");
        assert_eq!(
            app.setting_value(Setting::AudioRecorder),
            "auto: no microphone found"
        );
        assert_eq!(app.setting_value(Setting::TranslateCommand), "(not set)");
        assert_eq!(app.setting_value(Setting::SummaryCommand), "not set");
        assert!(
            app.setting_value(Setting::TranscribeCommand)
                .starts_with("auto: ")
        );

        app.set_audio_player("mpv");
        assert_eq!(take(), ["player"]);
        assert_eq!(app.setting_value(Setting::AudioPlayer), "mpv (not found)");
        app.set_audio_recorder("auto");
        assert_eq!(take(), ["recorder"]);
        app.set_transcribe_command("whisper");
        assert_eq!(take(), ["transcriber"]);
        app.set_transcribe_model("model.bin");
        assert_eq!(take(), ["transcriber"]);
        app.set_translate_command("translate {lang}");
        assert_eq!(take(), ["translator"]);
        assert_eq!(
            app.setting_value(Setting::TranslateCommand),
            "translate {lang} (not found)"
        );
        app.set_summary_command("summarise");
        assert_eq!(take(), ["summary"]);
        app.set_translate_language("de");
        app.change_setting(Setting::Mouse, 0);
        assert!(take().is_empty(), "other settings ask nothing");

        app.request_editor();
        assert_eq!(take(), ["editor"]);
        app.request_paste_picture();
        assert_eq!(take(), ["clipboard_tools"]);
        app.modal = None;
        app.open_doctor();
        assert_eq!(take(), ["environment"]);
        // Catching up looks for the program again: it may have come since.
        app.modal = None;
        app.perform(Action::CatchUp);
        assert_eq!(take(), ["summary"]);
    }

    fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, mods))
    }

    /// Alt-↑: from the composer to the newest message, whatever the composer holds.
    fn alt_up() -> InputEvent {
        key_mod(KeyCode::Up, KeyModifiers::ALT)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn click(column: u16, row: u16) -> InputEvent {
        mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    /// An app that has been drawn once at 100x30, so the hit map is filled.
    fn drawn() -> (App, Terminal<TestBackend>) {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        (app, terminal)
    }

    fn redraw(app: &mut App, terminal: &mut Terminal<TestBackend>) {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    /// Finds the screen position of `needle` in the last frame.
    fn find(terminal: &Terminal<TestBackend>, needle: &str) -> (u16, u16) {
        let screen = format!("{}", terminal.backend());
        for (row, line) in screen.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                // Line starts with a quote character from the Display impl.
                let col = crate::text::width(&line[..byte]) - 1;
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{screen}");
    }

    #[test]
    fn typing_and_sending() {
        let (mut app, _) = drawn();
        let before = app.rooms[0].messages.len();
        type_text(&mut app, "hello");
        app.on_event(key_mod(KeyCode::Enter, KeyModifiers::SHIFT));
        type_text(&mut app, "world");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[0].messages.len(), before + 1);
        assert_eq!(app.rooms[0].messages.last().unwrap().body, "hello\nworld");
        assert!(app.composer.is_empty());
        // Whitespace only is not sent.
        type_text(&mut app, "   ");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[0].messages.len(), before + 1);
    }

    #[test]
    fn clicking_a_room_opens_it_and_focuses_the_composer() {
        let (mut app, terminal) = drawn();
        let (col, row) = find(&terminal, "design");
        assert_eq!(app.rooms[4].unread, 5);
        app.on_event(click(col, row));
        assert_eq!(app.rooms[app.active].name, "design");
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.rooms[4].unread, 0);
    }

    #[test]
    fn clicking_panes_moves_focus() {
        let (mut app, terminal) = drawn();
        let (col, row) = find(&terminal, "Favourites");
        app.on_event(click(col, row));
        assert_eq!(app.focus, Pane::Sidebar);
        let (col, row) = find(&terminal, "Has anyone tried");
        app.on_event(click(col, row));
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(0));
        let (col, row) = find(&terminal, "Type a message");
        app.on_event(click(col, row));
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.timeline.selected, None);
    }

    #[test]
    fn alt_up_from_composer_walks_messages_and_down_returns() {
        let (mut app, _) = drawn();
        let last = app.rooms[0].messages.len() - 1;
        app.on_event(alt_up());
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(last));
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(last - 1));
        // Letters without a binding do nothing and are not typed into the draft.
        app.on_event(key(KeyCode::Char('x')));
        assert!(app.composer.is_empty());
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.timeline.selected, None);
    }

    #[test]
    fn key_releases_are_ignored_and_repeats_count() {
        let (mut app, _) = drawn();
        assert_eq!(app.focus, Pane::Composer);
        let with_kind = |c, kind| {
            InputEvent::Key(KeyEvent {
                kind,
                ..KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
            })
        };
        app.on_event(with_kind('a', KeyEventKind::Press));
        app.on_event(with_kind('a', KeyEventKind::Release));
        app.on_event(with_kind('b', KeyEventKind::Repeat));
        app.on_event(with_kind('b', KeyEventKind::Release));
        assert_eq!(app.composer.text(), "ab");
    }

    #[test]
    fn up_inside_multiline_draft_moves_the_cursor_first() {
        let (mut app, _) = drawn();
        type_text(&mut app, "one");
        app.on_event(key_mod(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut app, "two");
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.focus, Pane::Composer);
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.focus, Pane::Timeline);
    }

    /// The demo's first room with these messages instead: `(own, text)`.
    fn with_messages(messages: &[(bool, &str)]) -> App {
        let (mut app, _) = drawn();
        app.rooms[0].messages = messages
            .iter()
            .enumerate()
            .map(|(n, (own, body))| Message {
                id: n.to_string(),
                sender: if *own { OWN_NAME } else { "ann" }.to_owned(),
                body: (*body).to_owned(),
                own: *own,
                ..Message::default()
            })
            .collect();
        app
    }

    #[test]
    fn up_in_an_empty_composer_walks_into_the_messages() {
        let mut app = with_messages(&[(false, "hello"), (true, "mine"), (false, "bye")]);
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.composer.is_empty());
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(2));
    }

    #[test]
    fn edit_last_edits_the_own_latest_message() {
        let mut app = with_messages(&[
            (false, "hello"),
            (true, "first"),
            (true, "second"),
            (true, "a file"),
            (true, "gone"),
            (false, "bye"),
        ]);
        // Not everything of ours can be edited: the newest that can is taken.
        app.rooms[0].messages[3].file = Some(crate::model::Attachment {
            key: "k".into(),
            name: "a.pdf".into(),
            size: None,
            kind: crate::model::MediaKind::File,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                "mxc://example.org/a".into(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        app.rooms[0].messages[4].kind = MsgKind::Redacted;
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(2));
        assert_eq!(app.composer.text(), "second");
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.timeline.selected, None);

        // It is an edit like any other: Enter changes the message, nothing is added.
        type_text(&mut app, "!");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[0].messages.len(), 6);
        let edited = &app.rooms[0].messages[2];
        assert_eq!((edited.body.as_str(), edited.edited), ("second!", true));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.composer.is_empty());

        // Esc gives it up and leaves the composer empty again.
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(2));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.composer.is_empty());

        // While editing, Up goes to the messages and leaves the edit as it is.
        app.perform(Action::EditLast);
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.compose_mode, ComposeMode::Edit(2));
        assert_eq!(app.focus, Pane::Timeline);
    }

    #[test]
    fn edit_last_edits_an_action_as_an_action() {
        let mut app = with_messages(&[(true, "waves")]);
        app.rooms[0].messages[0].kind = MsgKind::Emote;
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));
        assert_eq!(app.composer.text(), "/me waves");
    }

    #[test]
    fn send_notice_action_command_and_edit_round_trip() {
        let (mut app, _terminal) = drawn();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        // Existing draft is stashed while composing `/notice `.
        type_text(&mut app, "keep draft");
        app.perform(Action::SendNotice);
        assert_eq!(app.composer.text(), "/notice ");
        type_text(&mut app, "**deploy** ok");
        app.on_event(key(KeyCode::Enter));
        let sent_notice =
            std::iter::from_fn(|| commands.try_recv().ok()).find_map(|cmd| match cmd {
                MatrixCmd::Send {
                    message: Outgoing::Notice { plain, html, .. },
                    ..
                } => Some((plain, html)),
                _ => None,
            });
        assert_eq!(
            sent_notice,
            Some((
                "**deploy** ok".to_owned(),
                Some("<strong>deploy</strong> ok".to_owned())
            ))
        );
        assert_eq!(app.composer.text(), "keep draft");

        // Palette lists SendNotice even unbound, and `/not` completes `/notice`.
        let pal = crate::palette::Palette::open(app.palette_context());
        let notice_entry = pal
            .entries
            .iter()
            .find(|e| e.target == crate::palette::Target::Action(Action::SendNotice))
            .expect("SendNotice in palette");
        assert!(notice_entry.enabled);
        assert_eq!(notice_entry.title, "Send a notice");
        assert!(
            crate::complete::COMMANDS
                .iter()
                .any(|(cmd, _)| *cmd == "/notice")
        );

        // Demo mode: `/notice` appends a `MsgKind::Notice` message, and editing it keeps `/notice `.
        let mut demo = App::demo();
        demo.composer.set_text("/notice heads up");
        demo.on_event(key(KeyCode::Enter));
        let last = demo.rooms[0].messages.last().unwrap();
        assert_eq!(last.kind, MsgKind::Notice);
        assert_eq!(last.body, "heads up");
        let idx = demo.rooms[0].messages.len() - 1;
        demo.edit_message(idx);
        assert_eq!(demo.composer.text(), "/notice heads up");
    }

    #[test]
    fn up_with_text_in_the_composer_selects_a_message_as_before() {
        let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
        type_text(&mut app, "draft");
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), "draft");
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(1));

        // Nor does it start an edit in the middle of a reply.
        let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
        app.timeline.selected = Some(1);
        app.perform(Action::Reply);
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.compose_mode, ComposeMode::Reply(1));
        assert_eq!(app.focus, Pane::Timeline);
    }

    #[test]
    fn edit_last_leaves_a_message_that_was_not_sent_to_the_messages_pane() {
        let mut app = with_messages(&[(true, "sent"), (true, "not sent")]);
        app.rooms[0].messages[1].state = SendState::Failed;
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(1));

        // One that is still on its way can be corrected.
        app.rooms[0].messages[1].state = SendState::Sending;
        app.perform(Action::Focus(Pane::Composer));
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(1));

        // So does one with an edit that could not be sent.
        let mut app = with_messages(&[(true, "sent"), (true, "edit not sent")]);
        app.rooms[0].messages[1].edit_error = Some("not allowed in this room".into());
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(1));
    }

    #[test]
    fn up_without_an_own_message_selects_a_message_as_before() {
        let mut app = with_messages(&[(false, "one"), (false, "two")]);
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.composer.is_empty());
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(1));
    }

    #[test]
    fn edit_last_follows_its_key() {
        let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
        app.keymap.apply_rebind(
            Context::Composer,
            Action::EditLast,
            KeyCode::F(8),
            KeyModifiers::NONE,
        );
        app.on_event(key(KeyCode::F(8)));
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));
        assert_eq!(app.composer.text(), "mine");
    }

    #[test]
    fn edit_last_is_in_the_palette_once_with_or_without_a_key() {
        let listed = |app: &mut App| {
            app.perform(Action::OpenPalette);
            let count = match &app.modal {
                Some(Modal::Palette(palette)) => (0..)
                    .map_while(|at| palette.entry_at(at))
                    .filter(|entry| entry.title == "Edit your last message")
                    .count(),
                _ => panic!("no palette"),
            };
            app.modal = None;
            count
        };
        let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
        assert_eq!(listed(&mut app), 1);
        app.keymap.apply_rebind(
            Context::Composer,
            Action::EditLast,
            KeyCode::F(8),
            KeyModifiers::NONE,
        );
        assert_eq!(listed(&mut app), 1);
    }

    #[test]
    fn edit_last_says_why_when_there_is_nothing_to_edit() {
        let toast = |app: &App| app.toast.as_ref().map(|(text, _)| text.clone());
        // Nothing of ours in the room.
        let mut app = with_messages(&[(false, "theirs")]);
        app.perform(Action::EditLast);
        assert_eq!(
            toast(&app).as_deref(),
            Some("There is no message of yours to edit here")
        );
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.timeline.selected, None);
        // Something is being written.
        let mut app = with_messages(&[(true, "mine")]);
        for c in "draft".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.perform(Action::EditLast);
        assert_eq!(
            toast(&app).as_deref(),
            Some("Finish what you are writing first")
        );
        assert_eq!(app.composer.text(), "draft");
        assert_eq!(app.compose_mode, ComposeMode::Normal);
    }

    #[test]
    fn edit_last_works_in_the_vim_preset_too() {
        let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
        app.keymap = Keymap::from_preset(keymap::Preset::Vim);
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));
        // Esc is "to the messages" there and leaves the edit as it is, like one begun
        // with `e`; Ctrl-C gives it up.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));
        app.on_event(key(KeyCode::Char('i')));
        assert_eq!(app.focus, Pane::Composer);
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn a_letter_is_text_while_the_room_filter_is_typed_into_whatever_it_is_bound_to() {
        const LETTERS: &str = "jkgGGli/??";
        let vim = "preset = \"vim\"\n";
        let own = "[keys.global]\nfocus_composer = \"j\"\n[keys.sidebar]\nsidebar_up = \"k\"\n";
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for keys in [vim, own] {
            let config = crate::config::Config::parse(keys).unwrap();
            let (mut app, mut terminal, mut commands) = connected();
            app.keymap = Keymap::from_config(&config).0;
            let list = |app: &mut App| {
                app.set_focus(Pane::Composer);
                app.sidebar.filter.clear();
                app.set_focus(Pane::Sidebar);
            };
            type Opens<'a> = &'a dyn Fn(&mut App, &mut Terminal<TestBackend>);
            let open: [(&str, Opens); 3] = [
                ("", &|app, _| app.perform(Action::FocusRoomFilter)),
                ("", &|app, terminal| {
                    redraw(app, terminal);
                    let (column, row) = find(terminal, "type to filter");
                    app.on_event(click(column, row));
                }),
                // A letter that the list has no use for opens it, too.
                ("e", &|app, _| app.on_event(key(KeyCode::Char('e')))),
            ];
            for (before, open) in open {
                list(&mut app);
                open(&mut app, &mut terminal);
                // (With Shift and without, as a terminal and a browser hand them over.)
                let mut shift = false;
                for letter in LETTERS.chars() {
                    shift = "G?".contains(letter) && !shift;
                    let mut letter = press(KeyCode::Char(letter));
                    if shift {
                        letter.modifiers = KeyModifiers::SHIFT;
                    }
                    // (A browser hands it over all the same.)
                    assert!(app.binds(letter), "{letter:?}");
                    app.on_event(InputEvent::Key(letter));
                }
                assert_eq!(app.sidebar.filter.as_str(), format!("{before}{LETTERS}"));
                assert_eq!(app.focus, Pane::Sidebar);
                assert!(app.modal.is_none() && !app.help_open);
                // The other keys do what they always do.
                assert!(app.binds(press(KeyCode::Down)));
                app.on_event(key_mod(KeyCode::Char('2'), KeyModifiers::ALT));
                assert_eq!(app.focus, Pane::Timeline);
            }
            // Emptied, it gives the letters back to the list.
            list(&mut app);
            type_text(&mut app, "e");
            app.on_event(key(KeyCode::Esc));
            assert!(app.binds(press(KeyCode::Char('j'))));
            app.sidebar.cursor = 1;
            app.on_event(key(KeyCode::Char('k')));
            assert_eq!(app.sidebar.cursor, 0);
            assert!(app.sidebar.filter.is_empty());
            app.on_event(key(KeyCode::Char('?')));
            assert!(app.help_open);
            drop(commands_sent(&mut commands));
        }
    }

    #[test]
    fn ctrl_c_gives_up_an_edit_or_a_reply_even_with_nothing_typed() {
        // An edit whose text was erased by hand.
        let mut app = with_messages(&[(true, "ab"), (false, "theirs")]);
        app.perform(Action::EditLast);
        app.on_event(key(KeyCode::Backspace));
        app.on_event(key(KeyCode::Backspace));
        assert!(app.composer.is_empty());
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(!app.should_quit);
        assert_eq!(app.rooms[0].messages[0].body, "ab");

        // The draft that waited behind the edit is back, not cleared with it.
        let mut app = with_messages(&[(true, "ab")]);
        type_text(&mut app, "draft");
        app.timeline.selected = Some(0);
        app.perform(Action::Edit);
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), "draft");

        // A reply that was begun and not written.
        let mut app = with_messages(&[(false, "theirs")]);
        app.timeline.selected = Some(0);
        app.perform(Action::Reply);
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        // With nothing to give up it still only says how to quit.
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.toast.is_some());
        assert!(!app.should_quit);
    }

    #[test]
    fn the_edit_banner_names_the_key_that_cancels() {
        let mut app = with_messages(&[(true, "mine")]);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        app.perform(Action::EditLast);
        redraw(&mut app, &mut terminal);
        find(&terminal, "✎ Editing your message · Esc cancel");

        // In the vim preset Esc goes to the messages; Ctrl-C is what cancels.
        app.keymap = Keymap::from_preset(keymap::Preset::Vim);
        redraw(&mut app, &mut terminal);
        find(&terminal, "✎ Editing your message · Ctrl-C cancel");

        // A key of its own for it is named first.
        app.keymap.apply_rebind(
            Context::Composer,
            Action::CancelCompose,
            KeyCode::F(9),
            KeyModifiers::NONE,
        );
        redraw(&mut app, &mut terminal);
        find(&terminal, "✎ Editing your message · F9 cancel");
        app.on_event(key(KeyCode::F(9)));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
    }

    #[test]
    fn reply_edit_delete_react() {
        let (mut app, _) = drawn();
        // Reply to the newest message.
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.focus, Pane::Composer);
        assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
        type_text(&mut app, "congrats");
        app.on_event(key(KeyCode::Enter));
        let sent = app.rooms[0].messages.last().unwrap();
        assert_eq!(sent.reply_to.as_ref().unwrap().0, "dave");
        assert_eq!(app.compose_mode, ComposeMode::Normal);

        // Edit it.
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Char('e')));
        assert_eq!(app.composer.text(), "congrats");
        type_text(&mut app, "!");
        let count = app.rooms[0].messages.len();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[0].messages.len(), count);
        let edited = app.rooms[0].messages.last().unwrap();
        assert_eq!((edited.body.as_str(), edited.edited), ("congrats!", true));

        // React via standalone QuickReact pill, then un-react.
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Char('r')));
        assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Pane::Timeline);
        let reactions = &app.rooms[0].messages.last().unwrap().reactions;
        assert_eq!((reactions.len(), reactions[0].key.as_str()), (1, "👍"));
        assert!(app.composer.is_empty());
        app.on_event(key(KeyCode::Char('r')));
        app.on_event(key(KeyCode::Enter));
        assert!(app.rooms[0].messages.last().unwrap().reactions.is_empty());
        // Typing any letter morphs QuickReact into full EmojiPicker carrying the query.
        app.on_event(key(KeyCode::Char('r')));
        type_text(&mut app, "rat");
        assert!(
            matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query == "rat")
        );
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[0].messages.last().unwrap().reactions[0].key, "🐀");
        app.on_event(key(KeyCode::Char('r')));
        type_text(&mut app, "rat");
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Char('r')));
        app.on_event(key(KeyCode::Esc));
        assert!(app.rooms[0].messages.last().unwrap().reactions.is_empty());

        // Copying hands the text to the event loop.
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(
            app.pending_copy.as_deref().map(String::as_str),
            Some("congrats!")
        );

        // Delete own, refuse to delete or edit someone else's.
        app.on_event(key(KeyCode::Delete));
        assert_eq!(app.rooms[0].messages.len(), count - 1);
        assert_eq!(app.rooms[0].messages.last().unwrap().sender, "dave");
        app.on_event(key(KeyCode::Delete));
        app.on_event(key(KeyCode::Char('e')));
        assert_eq!(app.rooms[0].messages.len(), count - 1);
        assert_eq!(app.focus, Pane::Timeline);
        assert!(app.toast.is_some());
    }

    #[test]
    fn escape_steps_back() {
        let (mut app, _) = drawn();
        app.on_event(key(KeyCode::F(1)));
        assert!(app.help_open);
        // Keys do not leak through the overlay.
        app.on_event(key(KeyCode::Char('x')));
        assert!(app.composer.is_empty());
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);

        app.on_event(alt_up());
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.compose_mode, ComposeMode::Normal);

        app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
        type_text(&mut app, "bo");
        assert_eq!(app.visible_rooms().len(), 1);
        app.on_event(key(KeyCode::Esc));
        assert!(app.sidebar.filter.is_empty());
        assert_eq!(app.focus, Pane::Sidebar);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Composer);
    }

    #[test]
    fn escape_closes_one_layer_at_a_time_down_to_no_chat() {
        let (mut app, mut terminal) = drawn();
        let left = app.active;
        assert!(
            screen_text(&terminal).contains('▌'),
            "the open room is marked"
        );

        // The help first.
        app.on_event(key(KeyCode::F(1)));
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open && !app.chat_closed());
        // From the messages back to the composer.
        app.on_event(alt_up());
        assert_eq!(app.focus, Pane::Timeline);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Composer);
        assert!(!app.chat_closed());
        // A reply that was begun is given up.
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(!app.chat_closed());
        // A thread is left for its room, where the focus was.
        app.on_event(alt_up());
        app.perform(Action::OpenThread);
        assert!(app.thread_open());
        assert_eq!(app.focus, Pane::Composer);
        app.on_event(key(KeyCode::Esc));
        assert!(!app.thread_open() && !app.chat_closed());
        assert_eq!(app.focus, Pane::Timeline);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Composer);
        assert!(!app.chat_closed());

        // Nothing is left to cancel: the chat closes.
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert!(app.room().is_none() && app.room_id().is_none());
        assert_eq!(app.focus, Pane::Sidebar);
        // The cursor is on the room that was left, and no room is the open one.
        assert_eq!(app.cursor_room(), Some(left));
        assert_eq!(app.open_index(), None);
        redraw(&mut app, &mut terminal);
        find(&terminal, "No chat open");
        let screen = screen_text(&terminal);
        assert!(!screen.contains('▌'), "{screen}");
        assert!(!screen.contains("Type a message"), "{screen}");

        // Once more changes nothing...
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert_eq!((app.focus, app.cursor_room()), (Pane::Sidebar, Some(left)));
        // ...but for a filter of the room list, which it clears as ever.
        type_text(&mut app, "bo");
        assert_eq!(app.visible_rooms().len(), 1);
        app.on_event(key(KeyCode::Esc));
        assert!(app.sidebar.filter.is_empty());
        assert!(app.chat_closed());
        assert_eq!(app.focus, Pane::Sidebar);
    }

    #[test]
    fn with_the_vim_preset_stepping_back_from_the_composer_needs_a_key_of_its_own() {
        let (mut app, _terminal) = drawn();
        let config =
            Config::parse("preset = \"vim\"\n[keys.composer]\nback = \"alt-q\"\n").unwrap();
        app.keymap = Keymap::from_config(&config).0;
        // Esc is the way to the messages there, and from the messages back.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Timeline);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Composer);
        assert!(!app.chat_closed());
        // The key given to `back` in the composer closes the chat.
        app.on_event(alt('q'));
        assert!(app.chat_closed());
        assert_eq!(app.focus, Pane::Sidebar);
    }

    #[test]
    fn the_room_that_was_left_is_filtered_like_any_other() {
        let (mut app, _terminal) = drawn();
        let left = app.active;
        assert!(!app.rooms[left].shows_unread());
        // Open, it stays in the list whatever the quick filters say...
        app.perform(Action::FilterUnread);
        assert!(app.visible_rooms().contains(&left));
        app.perform(Action::FilterUnread);
        // ...left, it is a room like the others.
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert_eq!(app.cursor_room(), Some(left));
        app.perform(Action::FilterUnread);
        assert!(!app.visible_rooms().contains(&left));
        assert!(app.cursor_room().is_some_and(|room| room != left));
        // Closed with the filter on, the cursor is on a room that is listed.
        let (mut app, _terminal) = drawn();
        app.perform(Action::FilterUnread);
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert!(app.cursor_room().is_some_and(|room| room != left));
    }

    /// The rooms of `connected`, with no chat open and nothing waiting to be read
    /// from the worker's side.
    fn closed() -> (
        App,
        Terminal<TestBackend>,
        tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
    ) {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        redraw(&mut app, &mut terminal);
        drain(&mut commands);
        (app, terminal, commands)
    }

    fn open_id(app: &App) -> Option<&str> {
        app.room().map(|room| room.id.as_str())
    }

    #[test]
    fn a_closed_chat_keeps_its_draft_and_gives_it_back() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        type_text(&mut app, "half");
        assert_eq!(drain(&mut commands), ["Typing(!a, true)"]);
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        // As a room switch does it: the typing notice is taken back, the draft goes
        // to the store and waits with its room. The worker stops the room's timeline.
        assert_eq!(
            drain(&mut commands),
            ["Typing(!a, false)", "SaveDraft(!a, 4 bytes)", "CloseRoom"]
        );
        assert!(app.composer.is_empty());
        assert_eq!(app.rooms[0].draft, "half");
        assert_eq!(app.compose_mode, ComposeMode::Normal);

        // Enter on the room that was left (the cursor is on it): the draft is back,
        // with the cursor at its end.
        app.on_event(key(KeyCode::Enter));
        assert!(!app.chat_closed());
        assert_eq!(open_id(&app), Some("!a"));
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.composer.text(), "half");
        assert_eq!(app.composer.cursor(), 4);
        assert!(app.rooms[0].draft.is_empty());
        let seen = drain(&mut commands);
        assert!(seen.contains(&"OpenRoom(!a)".to_owned()), "{seen:?}");
        // Nothing was written meanwhile: nothing is saved again.
        assert!(!seen.iter().any(|c| c.starts_with("SaveDraft")), "{seen:?}");

        // The same by a click on its row.
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "Alpha");
        app.on_event(click(col, row));
        assert_eq!(open_id(&app), Some("!a"));
        assert_eq!(app.composer.text(), "half");
        assert_eq!(app.focus, Pane::Composer);

        // An edit that was begun is given up before the chat can close, and the
        // draft behind it is what waits.
        app.on_matrix(timeline(&app, vec![remote("1", "me", "mine")]));
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Char('e')));
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(!app.chat_closed());
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert_eq!(app.rooms[0].draft, "half");
    }

    /// A reload of the page opened the room with the newest message, and what was being
    /// written in the other one looked lost (phone finding F16).
    #[test]
    fn the_first_list_opens_the_room_that_was_open_before() {
        let list = || {
            MatrixEvent::Rooms(vec![
                summary("!i", "Invited", RoomCategory::Invite, 0),
                summary("!a", "Alpha", RoomCategory::Room, 3),
                summary("!b", "Beta", RoomCategory::Room, 0),
            ])
        };
        let started = |reopen: Option<&str>| {
            let (handle, commands) = MatrixHandle::for_test();
            let config = crate::config::Config::default();
            let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
            if let Some(id) = reopen {
                app.set_reopen_room(id.to_owned());
            }
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@me:example.org".into(),
            });
            (app, commands)
        };
        let (mut app, mut commands) = started(Some("!b"));
        // An empty list decides nothing yet.
        app.on_matrix(MatrixEvent::Rooms(Vec::new()));
        app.on_matrix(list());
        assert_eq!(app.open_room_id(), Some("!b"));
        assert_eq!(app.cursor_room(), Some(app.active));
        assert!(app.sidebar.reveal_cursor);
        assert_eq!(app.rooms[1].unread, 3, "the other one is not read");
        assert!(
            drain(&mut commands)
                .iter()
                .any(|c| c.starts_with("OpenRoom"))
        );
        // Once: a later list keeps whatever is open.
        app.open_room(1);
        app.on_matrix(list());
        assert_eq!(app.open_room_id(), Some("!a"));
        // Left since, an invitation, or nothing remembered: the first conversation.
        for reopen in [Some("!gone"), Some("!i"), None] {
            let (mut app, _commands) = started(reopen);
            app.on_matrix(list());
            assert_eq!(app.open_room_id(), Some("!a"), "{reopen:?}");
        }
        // Of an account that is logged out: forgotten.
        let (mut app, _commands) = started(Some("!b"));
        app.on_matrix(MatrixEvent::LoggedOut);
        assert_eq!(app.reopen_room, None);
    }

    #[test]
    fn no_chat_opens_by_itself_when_the_room_list_changes() {
        let (mut app, mut terminal, mut commands) = closed();
        let invited = || summary("!i", "Invited", RoomCategory::Invite, 0);
        // The list in another order, with news in the room that was left: its
        // count grows like any other room's.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!a", "Alpha", RoomCategory::Room, 3),
            invited(),
        ]));
        assert!(app.chat_closed());
        assert_eq!(app.rooms[app.active].id, "!a");
        assert_eq!(app.rooms[app.active].unread, 3);
        assert_eq!(app.cursor_room(), Some(app.active));
        assert_eq!(app.focus, Pane::Sidebar);

        // The room that was left is gone (left elsewhere, or removed from it).
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!b", "Beta", RoomCategory::Room, 0),
            invited(),
        ]));
        assert!(app.chat_closed());
        assert!(app.room().is_none());
        assert!(app.active < app.rooms.len());
        assert_eq!(app.cursor_room(), Some(app.active));
        assert!(app.composer.is_empty());
        redraw(&mut app, &mut terminal);
        app.after_draw();
        find(&terminal, "No chat open");

        // Not even the first list after an empty one opens a room.
        app.on_matrix(MatrixEvent::Rooms(Vec::new()));
        assert!(app.chat_closed());
        redraw(&mut app, &mut terminal);
        app.after_draw();
        find(&terminal, "no rooms yet");
        find(&terminal, "No chat open");
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!b",
            "Beta",
            RoomCategory::Room,
            0,
        )]));
        assert!(app.chat_closed());
        let seen = drain(&mut commands);
        assert!(
            !seen
                .iter()
                .any(|c| c.starts_with("OpenRoom") || c.starts_with("MarkRead")),
            "{seen:?}"
        );

        // The user opens one: the room under the cursor.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(open_id(&app), Some("!b"));
        assert_eq!(drain(&mut commands), ["FetchMembers(!b)", "OpenRoom(!b)"]);
    }

    #[test]
    fn nothing_is_read_while_no_chat_is_open() {
        let (mut app, mut terminal, mut commands) = connected();
        let many = |n: usize| -> Vec<Message> {
            (0..n)
                .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
                .collect()
        };
        app.timeline.reached_start = true;
        drain(&mut commands);
        app.on_matrix(timeline(&app, many(5)));
        frame(&mut app, &mut terminal);
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 1);

        // More arrives for the room after it was closed: updates that were on
        // their way, and one that claims to be current.
        let late = timeline(&app, many(6));
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert_eq!(drain(&mut commands), ["CloseRoom"]);
        app.on_matrix(late);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages: many(7),
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: false,
        });
        assert_eq!(
            app.rooms[0].messages.len(),
            5,
            "nothing is put into the room"
        );
        // The server counts what is unread there, and the list shows it.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 2),
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!i", "Invited", RoomCategory::Invite, 0),
        ]));
        for _ in 0..3 {
            frame(&mut app, &mut terminal);
        }
        assert_eq!(app.rooms[0].unread, 2);
        assert!(app.rooms[0].bold);
        // No receipt, no request for history, nothing at all.
        assert_eq!(drain(&mut commands), Vec::<String>::new());

        // Opened again and seen, it is read.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(open_id(&app), Some("!a"));
        app.timeline.reached_start = true;
        app.on_matrix(timeline(&app, many(7)));
        frame(&mut app, &mut terminal);
        frame(&mut app, &mut terminal);
        assert!(marked_read(&mut commands) >= 1);
    }

    #[test]
    fn a_message_in_the_room_that_was_left_notifies_like_any_other() {
        use crate::matrix::Notice;
        use crate::notify::NotifyMode;
        let (mut app, _terminal, _commands) = connected();
        app.notify_mode = NotifyMode::Terminal;
        let notice = |room: &str| {
            MatrixEvent::Notice(Notice {
                room_id: room.into(),
                room: "Alpha".into(),
                sender: "ann".into(),
                body: "hello".into(),
                highlight: false,
                thread: None,
            })
        };
        // Open and on screen: the message is being watched.
        app.on_matrix(notice("!a"));
        assert!(app.pending_notices.is_empty());
        // Closed: nobody is looking at it.
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        app.on_matrix(notice("!a"));
        let (notices, ..) = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].room_id, "!a");

        // A count that rose there is news as well.
        app.detailed_notices.clear();
        app.shown_notices.clear();
        app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
        let mut alpha = summary("!a", "Alpha", RoomCategory::Room, 2);
        alpha.server_notifications = 2;
        app.on_matrix(MatrixEvent::Rooms(vec![
            alpha,
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!i", "Invited", RoomCategory::Invite, 0),
        ]));
        app.release_count_notices(Duration::ZERO);
        let (notices, ..) = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].body, "2 new messages");
    }

    #[test]
    fn the_room_list_keeps_the_focus_while_no_chat_is_open() {
        let (mut app, mut terminal) = drawn();
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        redraw(&mut app, &mut terminal);
        let cursor = app.sidebar.cursor;
        for event in [
            key(KeyCode::Tab),
            key(KeyCode::BackTab),
            key_mod(KeyCode::Left, KeyModifiers::ALT),
            key_mod(KeyCode::Right, KeyModifiers::ALT),
            key_mod(KeyCode::Up, KeyModifiers::ALT),
            key_mod(KeyCode::Down, KeyModifiers::ALT),
            alt('1'),
            alt('2'),
            alt('3'),
            key(KeyCode::PageUp),
            key(KeyCode::PageDown),
        ] {
            app.on_event(event.clone());
            assert_eq!(app.focus, Pane::Sidebar, "{event:?}");
            assert!(app.chat_closed(), "{event:?}");
            // Going nowhere does not move the list's cursor either.
            assert_eq!(app.sidebar.cursor, cursor, "{event:?}");
            assert_eq!(app.timeline.selected, None, "{event:?}");
        }
        // Moving about says nothing.
        assert!(app.toast.is_none());

        // A click where the chat was hits nothing.
        let (col, row) = find(&terminal, "No chat open");
        for (col, row) in [(col, row), (col + 20, row + 2), (col + 20, 27)] {
            app.on_event(click(col, row));
            app.on_event(mouse(MouseEventKind::ScrollUp, col, row));
            app.on_event(mouse(MouseEventKind::Down(MouseButton::Right), col, row));
            assert_eq!(app.focus, Pane::Sidebar);
            assert!(app.chat_closed() && app.modal.is_none());
        }
        assert_eq!(app.timeline.scroll, 0);

        // Letters go where they go in the room list, its filter; a paste too.
        // Nothing lands in a draft nobody sees.
        type_text(&mut app, "bo");
        assert_eq!(app.sidebar.filter.as_str(), "bo");
        app.on_event(InputEvent::Paste("b".into()));
        assert_eq!(app.sidebar.filter.as_str(), "bob");
        assert!(app.composer.is_empty());
        assert!(app.attachments().is_empty());
        // Ctrl-C has no draft to clear.
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.chat_closed());
        assert!(app.rooms.iter().all(|room| room.draft.is_empty()));
    }

    #[test]
    fn what_needs_an_open_chat_does_nothing_without_one() {
        // Every action that has a name, on the demo: none panics, and those about
        // the open chat leave everything as it is.
        for spec in keymap::ACTIONS {
            let (mut app, mut terminal) = drawn();
            app.on_event(key(KeyCode::Esc));
            assert!(app.chat_closed());
            app.perform(spec.action);
            redraw(&mut app, &mut terminal);
            app.after_draw();
            if spec.action.needs_open_chat() {
                assert!(app.chat_closed(), "{}", spec.name);
                assert!(app.modal.is_none(), "{}", spec.name);
                assert!(app.composer.is_empty(), "{}", spec.name);
                assert_eq!(app.focus, Pane::Sidebar, "{}", spec.name);
                assert_eq!(app.timeline.selected, None, "{}", spec.name);
                assert!(app.attachments().is_empty(), "{}", spec.name);
                assert!(app.editor_request.is_none(), "{}", spec.name);
                assert!(app.pending_copy.is_none(), "{}", spec.name);
            }
        }
        // With an account: none of them sends anything.
        for spec in keymap::ACTIONS
            .iter()
            .filter(|spec| spec.action.needs_open_chat())
        {
            let (mut app, mut terminal, mut commands) = closed();
            app.perform(spec.action);
            frame(&mut app, &mut terminal);
            assert_eq!(drain(&mut commands), Vec::<String>::new(), "{}", spec.name);
            assert!(app.chat_closed(), "{}", spec.name);
        }
        // A command says why nothing happened.
        let (mut app, _terminal, _commands) = closed();
        app.perform(Action::Search);
        assert_eq!(toast_text(&app), Some("No chat is open"));

        // The room-level ones are about the room under the cursor, as always in
        // the room list.
        let (mut app, _terminal, _commands) = closed();
        app.perform(Action::RoomInfo);
        match &app.modal {
            Some(Modal::RoomInfo(info)) => assert_eq!(info.room_id, "!a"),
            other => panic!("no room info: {other:?}"),
        }
        assert!(app.chat_closed());
    }

    #[test]
    fn the_palette_offers_nothing_about_a_chat_that_is_not_open() {
        use crate::palette::Target;
        let (mut app, _terminal) = drawn();
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::OpenPalette);
        let Some(Modal::Palette(palette)) = &app.modal else {
            panic!("no palette");
        };
        let entries: Vec<_> = (0..).map_while(|at| palette.entry_at(at)).collect();
        for entry in &entries {
            if let Target::Action(action) = entry.target
                && action.needs_open_chat()
            {
                assert!(!entry.enabled, "{}", entry.title);
            }
        }
        let enabled = |action: Action| {
            entries
                .iter()
                .find(|entry| matches!(entry.target, Target::Action(a) if a == action))
                .unwrap_or_else(|| panic!("no entry for {action:?}"))
                .enabled
        };
        assert!(!enabled(Action::Attach));
        assert!(!enabled(Action::OpenEmoji));
        assert!(!enabled(Action::Search));
        assert!(!enabled(Action::Focus(Pane::Composer)));
        assert!(!enabled(Action::ToggleUnread));
        assert!(enabled(Action::SearchEverywhere));
        assert!(enabled(Action::FocusRoomFilter));
        assert!(enabled(Action::RoomInfo));
        assert!(enabled(Action::NewRoom));
        // No room is "the current one".
        for entry in &entries {
            if matches!(entry.target, Target::Room(_)) {
                assert_ne!(entry.hint.as_deref(), Some("current"), "{}", entry.title);
            }
        }
    }

    #[test]
    fn everything_that_opens_a_room_opens_one_again() {
        // The notification of another room, and of the room that was left.
        for room in ["!b", "!a"] {
            let (mut app, _terminal, mut commands) = closed();
            app.on_matrix(MatrixEvent::NoticeClicked {
                room_id: room.into(),
                event: None,
            });
            assert_eq!(open_id(&app), Some(room));
            assert_eq!(app.focus, Pane::Composer);
            let seen = drain(&mut commands);
            assert!(seen.contains(&format!("OpenRoom({room})")), "{seen:?}");
        }

        // A link to a room.
        let (mut app, _terminal, mut commands) = closed();
        app.rooms[1].id = "!b:example.org".into();
        assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org"));
        assert_eq!(open_id(&app), Some("!b:example.org"));
        assert!(drain(&mut commands).contains(&"OpenRoom(!b:example.org)".to_owned()));

        // The command palette's list of rooms.
        let (mut app, _terminal, mut commands) = closed();
        app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
        type_text(&mut app, "Beta");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(open_id(&app), Some("!b"));
        assert_eq!(app.focus, Pane::Composer);
        assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));

        // The room list's filter, then Enter.
        let (mut app, _terminal, _commands) = closed();
        app.on_event(key_mod(KeyCode::Char('k'), KeyModifiers::CONTROL));
        type_text(&mut app, "bet");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(open_id(&app), Some("!b"));

        // Ctrl-↓ and Ctrl-↑ step from the list's cursor, which is on the room that
        // was left, and the room that opens is the one to write in.
        let (mut app, _terminal, mut commands) = closed();
        app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
        assert_eq!(open_id(&app), Some("!b"));
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.cursor_room(), app.open_index());
        assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));
        let (mut app, _terminal, _commands) = closed();
        app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
        assert_eq!(open_id(&app), Some("!i"));
        assert_eq!(app.cursor_room(), app.open_index());

        // A jump to a message (a search hit, a link to a message): in another room,
        // and in the room that was left, whose messages are not on screen.
        for room in ["!b", "!a"] {
            let (mut app, _terminal, mut commands) = closed();
            app.rooms[0].messages = vec![remote("1", "ann", "already loaded")];
            app.jump_to_event(room.into(), "$ev1".into(), None);
            let generation = app.next_gen;
            assert_eq!(
                drain(&mut commands),
                [format!("OpenEvent({room}, generation {generation})")]
            );
            // Until it arrives nothing changes.
            assert!(app.chat_closed());
            assert_eq!(app.timeline.selected, None);
            app.on_matrix(MatrixEvent::Timeline {
                room_id: room.into(),
                generation,
                messages: vec![remote("1", "ann", "the one")],
                reached_start: true,
                detached: None,
            });
            assert_eq!(open_id(&app), Some(room));
            assert_eq!(app.focus, Pane::Timeline);
            assert_eq!(app.timeline.selected, Some(0));
            assert_eq!(app.messages().len(), 1);
        }

        // An invitation: opened from the list, then accepted.
        let (mut app, _terminal, mut commands) = closed();
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(open_id(&app), Some("!i"));
        drain(&mut commands);
        app.perform(Action::AcceptInvite);
        assert_eq!(drain(&mut commands), ["Join(!i)"]);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!i", "Invited", RoomCategory::Room, 0),
        ]));
        assert_eq!(open_id(&app), Some("!i"));
        assert!(drain(&mut commands).contains(&"OpenRoom(!i)".to_owned()));

        // A room that was asked for (joined by a command, created, a chat begun)
        // opens when the list has it.
        let (mut app, _terminal, mut commands) = closed();
        app.manage.record_pending_open("!n".into());
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!n", "New", RoomCategory::Room, 0),
        ]));
        assert_eq!(open_id(&app), Some("!n"));
        assert_eq!(app.focus, Pane::Composer);
        assert!(drain(&mut commands).contains(&"OpenRoom(!n)".to_owned()));

        // In the demo, a thread from the list of a room's threads.
        let (mut app, _terminal) = drawn();
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        let left = app.active;
        app.jump_to_event(app.rooms[left].id.clone(), "demo:0".into(), None);
        assert_eq!(app.open_index(), Some(left));
        assert_eq!(app.timeline.selected, Some(0));
    }

    #[test]
    fn with_the_setting_off_escape_stops_at_the_composer() {
        use crate::modal::Setting;
        let config = Config {
            esc_closes_chat: false,
            ..Config::default()
        };
        assert!(!App::new(&config, std::path::PathBuf::new(), None).esc_closes_chat);
        assert!(App::new(&Config::default(), std::path::PathBuf::new(), None).esc_closes_chat);

        let (mut app, mut terminal, mut commands) = connected();
        let dir = std::env::temp_dir().join(format!("matrix-rat-esc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("config.toml");
        app.set_config_file(&file);
        // The settings row (and the palette's entry) writes it to the configuration.
        app.perform(Action::Setting(Setting::EscClosesChat));
        assert!(!app.esc_closes_chat);
        assert!(!Config::load(&file).unwrap().esc_closes_chat);
        assert_eq!(app.setting_value(Setting::EscClosesChat), "off");

        drain(&mut commands);
        type_text(&mut app, "x");
        drain(&mut commands);
        for _ in 0..3 {
            app.on_event(key(KeyCode::Esc));
            assert!(!app.chat_closed());
            assert_eq!(app.focus, Pane::Composer);
            assert_eq!(open_id(&app), Some("!a"));
            assert_eq!(app.composer.text(), "x");
        }
        assert_eq!(drain(&mut commands), Vec::<String>::new());
        // The steps before it are as they are with it on.
        app.on_event(alt('1'));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Composer);
        redraw(&mut app, &mut terminal);
        find(&terminal, "Alpha");

        // On again, the chat closes; switched off with no chat open, the room that
        // was left is back: there is no such state without the setting.
        app.perform(Action::Setting(Setting::EscClosesChat));
        assert!(Config::load(&file).unwrap().esc_closes_chat);
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        app.perform(Action::Setting(Setting::EscClosesChat));
        assert!(!app.chat_closed());
        assert_eq!(open_id(&app), Some("!a"));
        assert_eq!(app.composer.text(), "x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_the_chat_shows_a_room_list_that_was_put_away() {
        let (mut app, mut terminal) = drawn();
        app.perform(Action::ToggleSidebar);
        assert!(app.sidebar.hidden);
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("1 Rooms"));

        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert_eq!(app.focus, Pane::Sidebar);
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        // The list is the one pane there is; the setting is as the user left it.
        assert!(screen.contains("1 Rooms"), "{screen}");
        assert!(!screen.contains("Type a message"), "{screen}");
        assert!(app.sidebar.hidden);

        // Shown again by its key, the list keeps the focus, next to the empty chat
        // area; put away again, it stays: it is all there is to see.
        app.perform(Action::ToggleSidebar);
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(screen.contains("1 Rooms") && screen.contains("No chat open"));
        app.perform(Action::ToggleSidebar);
        assert_eq!(app.focus, Pane::Sidebar);
        redraw(&mut app, &mut terminal);
        assert!(screen_text(&terminal).contains("1 Rooms"));

        // A room is opened: the list is put away again.
        app.on_event(key(KeyCode::Enter));
        assert!(!app.chat_closed());
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(!screen.contains("1 Rooms"), "{screen}");
        assert!(screen.contains("Type a message"), "{screen}");

        // In a narrow window the list takes the chat's place in the same way.
        let (mut app, _) = drawn();
        let mut narrow = Terminal::new(TestBackend::new(50, 20)).unwrap();
        redraw(&mut app, &mut narrow);
        assert!(!screen_text(&narrow).contains("1 Rooms"));
        app.on_event(key(KeyCode::Esc));
        redraw(&mut app, &mut narrow);
        let screen = screen_text(&narrow);
        assert!(screen.contains("1 Rooms"), "{screen}");
        assert!(!screen.contains("No chat open"), "{screen}");
    }

    #[test]
    fn a_new_session_starts_with_a_room_open_again() {
        let (mut app, _terminal, mut commands) = closed();
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(!app.chat_closed());
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        drain(&mut commands);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
        ]));
        assert_eq!(open_id(&app), Some("!a"));
        assert!(drain(&mut commands).contains(&"OpenRoom(!a)".to_owned()));
    }

    #[test]
    fn filter_then_enter_opens_the_match() {
        let (mut app, _) = drawn();
        app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
        type_text(&mut app, "nix");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[app.active].name, "nixos");
        assert_eq!(app.focus, Pane::Composer);
        assert!(app.sidebar.filter.is_empty());
    }

    #[test]
    fn drafts_stay_with_their_room_and_edits_do_not_leak() {
        let (mut app, _) = drawn();
        type_text(&mut app, "draft for rust");
        app.open_room(2);
        assert!(app.composer.is_empty());
        type_text(&mut app, "draft for bob");
        app.open_room(0);
        assert_eq!(app.composer.text(), "draft for rust");
        app.composer.take();

        // Start editing in room 0, then switch: the edit text must not follow.
        app.timeline.selected = Some(5);
        app.focus = Pane::Timeline;
        app.on_event(key(KeyCode::Char('e')));
        assert!(matches!(app.compose_mode, ComposeMode::Edit(5)));
        app.open_room(2);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), "draft for bob");
        app.open_room(0);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn no_rooms_is_a_calm_empty_state() {
        let (mut app, mut terminal) = drawn();
        app.rooms.clear();
        redraw(&mut app, &mut terminal);
        type_text(&mut app, "hello");
        for code in [
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Enter,
            KeyCode::Delete,
            KeyCode::Tab,
        ] {
            app.on_event(key(code));
            app.on_event(key(KeyCode::Char('e')));
            app.on_event(key(KeyCode::Char('r')));
            redraw(&mut app, &mut terminal);
        }
        app.on_event(click(40, 10));
        app.on_event(click(5, 5));
        redraw(&mut app, &mut terminal);
    }

    #[test]
    fn status_hints_are_clickable() {
        let (mut app, mut terminal) = drawn();
        app.on_event(alt_up());
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "reply");
        app.on_event(click(col, row));
        assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
        assert_eq!(app.focus, Pane::Composer);
    }

    #[test]
    fn narrow_mode_has_a_rooms_button() {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(50, 20)).unwrap();
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "rooms");
        app.on_event(click(col, row));
        assert_eq!(app.focus, Pane::Sidebar);
    }

    fn alt(c: char) -> InputEvent {
        key_mod(KeyCode::Char(c), KeyModifiers::ALT)
    }

    #[test]
    fn emoji_picker_inserts_at_the_cursor() {
        let (mut app, mut terminal) = drawn();
        type_text(&mut app, "ab");
        app.on_event(key(KeyCode::Left));
        app.on_event(alt('e'));
        assert!(matches!(app.modal, Some(Modal::Emoji(_))));
        // Typing searches; Enter takes the first match and closes.
        type_text(&mut app, "thumbsup");
        assert_eq!(app.composer.text(), "ab");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), "a👍b");
        assert_eq!(app.focus, Pane::Composer);

        // Arrow keys move through the grid: RECENT has 👍, so Down enters SMILEYS & EMOTION
        // (skipping section headers) before Right/Down/Left picks row 1 col 0 of Smileys.
        app.on_event(alt('e'));
        redraw(&mut app, &mut terminal);
        let columns = match &app.modal {
            Some(Modal::Emoji(picker)) => {
                assert_eq!(picker.recent_len(), 1);
                picker.columns
            }
            _ => unreachable!(),
        };
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Enter));
        let expected = emojis::Group::SmileysAndEmotion
            .emojis()
            .nth(columns)
            .unwrap()
            .as_str();
        assert_eq!(app.composer.text(), format!("a👍{expected}b"));

        // Esc closes without inserting.
        app.on_event(alt('e'));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), format!("a👍{expected}b"));
    }

    /// In the terminal Shift keeps the window open, which stands above the message box.
    #[test]
    fn with_shift_the_emoji_window_stays_and_marks_what_was_picked() {
        let (mut app, mut terminal) = drawn();
        app.on_event(alt('e'));
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "😃");
        let InputEvent::Mouse(mut press) = click(col, row) else {
            unreachable!()
        };
        press.modifiers = KeyModifiers::SHIFT;
        app.on_event(InputEvent::Mouse(press));
        redraw(&mut app, &mut terminal);
        let Some(Modal::Emoji(picker)) = &app.modal else {
            panic!("the window is closed");
        };
        assert!(matches!(
            picker.selected(),
            Some(crate::modal::Pick::Unicode(emoji)) if emoji.as_str() == "😃"
        ));
        assert_eq!(find(&terminal, "😃"), (col, row), "the grid stays");
        assert_eq!(app.composer.text(), "😃");
        // The box below shows it already.
        let area = app.composer_view.area;
        assert_eq!(terminal.backend().buffer()[(area.x, area.y)].symbol(), "😃");
        // Enter goes on from there.
        app.on_event(key_mod(KeyCode::Enter, KeyModifiers::SHIFT));
        assert!(app.modal.is_some());
        assert_eq!(app.composer.text(), "😃😃");
    }

    #[test]
    fn emoji_picker_by_mouse() {
        let (mut app, mut terminal) = drawn();
        let (col, row) = find(&terminal, "🙂");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Emoji(_))));
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "😃");
        app.on_event(click(col, row));
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), "😃");

        // Clicking outside closes it; clicks do not reach what is underneath.
        app.on_event(alt('e'));
        redraw(&mut app, &mut terminal);
        app.on_event(click(5, 5));
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.active, 0);
    }

    fn summary(id: &str, name: &str, category: RoomCategory, notifications: u64) -> RoomSummary {
        RoomSummary {
            encrypted: false,
            id: id.into(),
            name: name.into(),
            category,
            notifications,
            preview: None,
            server_notifications: notifications,
            mention: false,
            mentions: 0,
            unread: notifications > 0,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: category == RoomCategory::Person,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        }
    }

    #[test]
    fn login_flow() {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        app.rooms.clear();
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        redraw(&mut app, &mut terminal);
        // Homeserver is prefilled; replace it, then fill in the rest.
        for _ in 0.."matrix.org".len() {
            app.on_event(key(KeyCode::Backspace));
        }
        type_text(&mut app, "example.org");
        app.on_event(key(KeyCode::Enter));
        type_text(&mut app, "alice");
        app.on_event(key(KeyCode::Tab));
        type_text(&mut app, "secret");
        app.on_event(key(KeyCode::Enter));
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("login form closed early");
        };
        assert_eq!(
            (form.homeserver.as_str(), form.username.as_str()),
            ("example.org", "alice")
        );
        assert!(form.busy.is_some());
        // The password is not kept around after submitting.
        assert!(form.password.is_empty());
        // Input is locked while busy.
        type_text(&mut app, "x");
        redraw(&mut app, &mut terminal);

        app.on_matrix(MatrixEvent::LoginFailed("wrong password".into()));
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("login form closed on failure");
        };
        assert!(form.busy.is_none());
        assert_eq!(form.error.as_deref(), Some("wrong password"));
        redraw(&mut app, &mut terminal);
        find(&terminal, "wrong password");

        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        assert!(app.modal.is_none());
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        // The login was typed a moment ago: asked at the pause.
        assert!(app.modal.is_none());
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        arm_recovery(&mut app);
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        app.on_matrix(MatrixEvent::RecoverResult(Err("bad key".into())));
        redraw(&mut app, &mut terminal);
        find(&terminal, "bad key");
        app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
        assert!(app.modal.is_none());
        // Asked once per session only.
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        pause_typing(&mut app);
        assert!(app.modal.is_none());

        // A new login starts clean and asks again, once the emoji picker and the help
        // are closed (it waits for them, as for the typing); Ctrl-Z still works behind a
        // popup.
        type_text(&mut app, "left over");
        app.on_matrix(MatrixEvent::NeedLogin {
            reason: Some("expired".into()),
        });
        assert!(app.composer.is_empty() && app.rooms.is_empty() && app.user_id.is_none());
        app.on_event(key_mod(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert!(app.suspend_requested);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_event(alt('e'));
        app.help_open = true;
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Emoji(_))));
        assert!(app.help_open);
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("Unlock encrypted history"));
        // The emoji picker closes; the help is still open.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(app.help_open);
        pause_typing(&mut app);
        assert!(app.modal.is_none());
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("Unlock encrypted history"));
        // The help closes too: now it is asked.
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        redraw(&mut app, &mut terminal);
        find(&terminal, "Unlock encrypted history");
        type_text(&mut app, "abc");
        app.on_event(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL));
        let Some(Modal::Recovery(form)) = &app.modal else {
            unreachable!()
        };
        assert!(form.key.is_empty());
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "Later");
        app.on_event(click(col, row));
        assert!(app.modal.is_none());
    }

    /// A recovery the user asked for (the window opened from the keys or the
    /// verification popup, before any prompt) counts as the session's prompt: a
    /// "needs the key" coming after it succeeded does not open the window again.
    #[test]
    fn a_recovery_that_succeeded_is_not_asked_for_again() {
        let (mut app, _terminal) = drawn();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
        assert!(app.modal.is_none());
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        assert!(app.modal.is_none());
        pause_typing(&mut app);
        assert!(app.modal.is_none());
    }

    /// The user paused typing (rather than waiting for it), and the tick saw it.
    fn pause_typing(app: &mut App) {
        app.after_a_pause();
        app.on_tick();
    }

    /// The guard time of the recovery key popup that opened by itself is over (rather
    /// than waited for).
    fn arm_recovery(app: &mut App) {
        if let Some(Modal::Recovery(form)) = &mut app.modal {
            form.armed_at = Instant::now().checked_sub(crate::verify::GUARD);
        }
    }

    /// The recovery key popup does not open in the middle of typing (what is typed
    /// would go into its key field, and an Enter would send it as a key): it waits for
    /// the pause, and so does a room given on the command line.
    #[test]
    fn the_recovery_key_is_asked_for_at_a_pause_in_the_typing() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        drain(&mut commands);
        assert_eq!(app.focus, Pane::Composer);
        type_text(&mut app, "Lounge");
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        assert!(app.modal.is_none());
        // A room given on the command line waits too: the key comes first.
        app.startup_target = Some("!b:example.org".into());
        type_text(&mut app, " plans");
        app.on_tick();
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), "Lounge plans");
        assert!(app.startup_target.is_some());
        // The Enter sends the message, not a key.
        app.on_event(key(KeyCode::Enter));
        assert!(app.composer.is_empty());
        let sent = drain(&mut commands);
        assert!(!sent.iter().any(|command| command == "Recover"), "{sent:?}");
        app.on_tick();
        assert!(app.modal.is_none());

        // The pause: asked now, with an empty key field.
        pause_typing(&mut app);
        let Some(Modal::Recovery(form)) = &app.modal else {
            panic!("not asked at the pause: {:?}", app.modal);
        };
        assert!(form.key.is_empty());
        redraw(&mut app, &mut terminal);
        find(&terminal, "Unlock");
        assert!(app.startup_target.is_some());
        // Later: the room given opens, and the popup is not asked again this session.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(app.startup_target.is_none());
        assert_eq!(app.room_id().as_deref(), Some("!b:example.org"));
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        pause_typing(&mut app);
        assert!(app.modal.is_none());
        assert!(!app.recovery_due);

        // Not over another popup, nor the login form: it waits for them to close.
        let (mut app, _terminal, _commands) = connected();
        app.on_event(key(KeyCode::F(2)));
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        let (mut app, _terminal, _commands) = connected();
        app.modal = Some(Modal::Login(LoginForm::default()));
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Login(_))));

        // A device that got its keys before the pause (by a verification) is not
        // asked.
        let (mut app, _terminal, _commands) = connected();
        type_text(&mut app, "hi");
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::Ready));
        pause_typing(&mut app);
        assert!(app.modal.is_none());
        // Nor is the next session, for news of the one that ended.
        type_text(&mut app, "hi");
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        pause_typing(&mut app);
        assert!(app.modal.is_none());
    }

    /// Nor does it open over a message that is not sent yet, however long the pause. A room given
    /// on the command line does not wait for that.
    #[test]
    fn the_recovery_key_is_asked_for_once_the_message_is_sent() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        type_text(&mut app, "shall we meet at ");
        pause_typing(&mut app);
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        type_text(&mut app, "eight?");
        assert_eq!(app.composer.text(), "shall we meet at eight?");
        drain(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert!(app.composer.is_empty());
        let sent = drain(&mut commands);
        assert!(!sent.iter().any(|command| command == "Recover"), "{sent:?}");
        pause_typing(&mut app);
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));

        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        type_text(&mut app, "a draft");
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.startup_target = Some("!b:example.org".into());
        app.maybe_open_startup_target();
        assert_eq!(app.room_id().as_deref(), Some("!a:example.org"));
        app.verify.last_key = None;
        app.maybe_open_startup_target();
        assert_eq!(app.room_id().as_deref(), Some("!b:example.org"));
    }

    /// An Enter (or a click on Unlock) right as the popup opened by itself was meant
    /// for what was there before: it sends nothing. After the guard time it does.
    #[test]
    fn an_enter_right_as_the_recovery_prompt_opens_sends_no_key() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        // Nobody typing: at once.
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, " Unlock ");
        app.on_event(click(col + 1, row));
        assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
        let Some(Modal::Recovery(form)) = &app.modal else {
            panic!("the popup closed: {:?}", app.modal);
        };
        assert!(!form.busy);
        assert_eq!(form.key.as_str(), "EsTc 1234");
        assert!(form.armed_at.is_some_and(|at| at > Instant::now()));
        // Its guard time is the set-up offer's.
        assert!(!RecoveryForm::prompted().armed());
        assert!(
            RecoveryForm::prompted()
                .armed_at
                .is_some_and(|at| at <= Instant::now() + crate::verify::GUARD)
        );

        arm_recovery(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(commands_sent(&mut commands), ["Recover"]);
        assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
    }

    /// Opened by hand ("Verify this device" from the palette or the status line, with
    /// no other device to ask) the popup is there at once, typing or not, and Unlock
    /// counts at once: the user asked for it.
    #[test]
    fn the_recovery_key_popup_opened_by_hand_is_there_at_once() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Security(crate::matrix::Security {
            device: crate::matrix::DeviceTrust::Unverified,
            identity: crate::matrix::Identity::Present,
            other_devices: false,
            recovery: RecoveryStatus::NeedsKey,
            ..Default::default()
        }));
        type_text(&mut app, "draft");
        assert!(app.verify.typing());
        drain(&mut commands);
        app.perform(Action::StartVerification);
        let Some(Modal::Recovery(form)) = &app.modal else {
            panic!("not opened by hand: {:?}", app.modal);
        };
        assert!(form.armed_at.is_none() && form.armed());
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(commands_sent(&mut commands), ["Recover"]);
        // A "needs the key" arriving while it is open does not open a second one
        // later.
        app.on_matrix(MatrixEvent::RecoverResult(Err("bad key".into())));
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        pause_typing(&mut app);
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// The worker can be a while at it (it sees to it that this device is signed): the window
    /// can be closed and the app quit meanwhile, and what came of the key is told all the same.
    #[test]
    fn the_recovery_key_popup_can_be_closed_while_the_key_is_at_work() {
        for (result, told) in [
            (Ok(Recovered::All), "Encrypted history unlocked"),
            (Err("bad key".to_owned()), "Recovery failed: bad key"),
        ] {
            let (mut app, mut terminal, mut commands) = connected();
            app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
            app.open_modal(Modal::Recovery(RecoveryForm::default()));
            type_text(&mut app, "EsTc 1234");
            app.on_event(key(KeyCode::Enter));
            assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
            drain(&mut commands);
            app.on_event(key(KeyCode::Esc));
            assert!(app.modal.is_none(), "{:?}", app.modal);
            redraw(&mut app, &mut terminal);
            find(&terminal, "Still unlocking your encrypted history");
            app.on_matrix(MatrixEvent::RecoverResult(result));
            assert!(app.modal.is_none(), "{:?}", app.modal);
            redraw(&mut app, &mut terminal);
            find(&terminal, told);
        }
        // Quitting from the window itself.
        let (mut app, _terminal, _commands) = connected();
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        app.on_event(key_mod(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    /// The names of the commands sent, without what they are about.
    fn names_sent(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        commands_sent(commands)
            .iter()
            .map(|said| said.split('(').next().unwrap_or_default().to_owned())
            .collect()
    }

    /// A login under way, stopped with Esc after it had begun to be saved.
    fn login_stopped_too_late() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.perform(Action::LoginBrowser);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(names_sent(&mut commands), ["LoginBrowser", "CancelLogin"]);
        (app, commands)
    }

    #[test]
    fn a_login_stopped_too_late_goes_on_and_says_so() {
        let (mut app, mut commands) = login_stopped_too_late();
        // The form was free for a moment, and another login asked for: the worker did not
        // take it.
        app.perform(Action::LoginBrowser);
        assert_eq!(names_sent(&mut commands), ["LoginBrowser"]);
        app.on_matrix(MatrixEvent::LoginTooLateToStop);

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        redraw(&mut app, &mut terminal);
        find(
            &terminal,
            "This login cannot be stopped any more; it is over in",
        );
        assert!(!screen_text(&terminal).contains("Esc cancel"));
        // No key and no button does anything until it is done.
        assert!(!app.has_dismissible_overlay());
        for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('x')] {
            app.on_event(key(code));
        }
        app.perform(Action::LoginSubmit);
        app.perform(Action::LoginBrowser);
        app.perform(Action::LoginQr);
        assert!(names_sent(&mut commands).is_empty());
        redraw(&mut app, &mut terminal);
        find(
            &terminal,
            "This login cannot be stopped any more; it is over in",
        );
        let mut phone = Terminal::new(TestBackend::new(36, 23)).unwrap();
        redraw(&mut app, &mut phone);
        find(&phone, "This login cannot be stopped");
        find(&phone, "any more; it is over in a");

        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        assert!(app.modal.is_none());
        let toast = app.toast.as_ref().map(|(text, _)| text.as_str());
        assert_eq!(
            toast,
            Some("It was too late to stop: this device is logged in")
        );
    }

    #[test]
    fn a_login_stopped_too_late_that_fails_gives_the_form_back() {
        let (mut app, mut commands) = login_stopped_too_late();
        // A login by a code asked for meanwhile is not left running unseen either.
        app.perform(Action::LoginQr);
        app.on_matrix(MatrixEvent::LoginTooLateToStop);
        assert_eq!(names_sent(&mut commands), ["LoginQr", "CancelLogin"]);
        app.on_matrix(MatrixEvent::LoginFailed("the disk is full".into()));
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        assert!(form.busy.is_none() && form.code.is_none());
        assert_eq!(form.error.as_deref(), Some("the disk is full"));
        app.perform(Action::LoginBrowser);
        assert_eq!(names_sent(&mut commands), ["LoginBrowser"]);
    }

    #[test]
    fn reauth_flow_keeps_identity_fixed_and_submits_reauth() {
        use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
        let (mut app, _terminal, mut commands) = connected();
        while commands.try_recv().is_ok() {}

        let pw_target = ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        };
        app.on_matrix(MatrixEvent::NeedReauth {
            target: pw_target,
            reason: "Your session expired.".into(),
        });
        assert!(matches!(app.modal, Some(Modal::Login(_))));

        // Typing goes straight to password; fixed homeserver & account stay untouched even on Tab.
        type_text(&mut app, "secretpw");
        app.on_event(key(KeyCode::Tab));
        {
            let Some(Modal::Login(form)) = &app.modal else {
                panic!("expected Login modal");
            };
            assert!(form.is_reauth());
            assert_eq!(form.homeserver, "https://example.org");
            assert_eq!(form.username, "@alice:example.org");
            assert_eq!(form.password, "secretpw");
            assert_eq!(form.focus, crate::modal::LoginForm::PASSWORD_BUTTON);
        }
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            commands.try_recv().unwrap(),
            MatrixCmd::ReauthPassword { password } if password.as_str() == "secretpw"
        ));

        // Failure keeps re-authenticate mode open so the user can retry.
        app.on_matrix(MatrixEvent::LoginFailed("wrong password".into()));
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("expected Login modal");
        };
        assert!(form.is_reauth());
        assert_eq!(form.error.as_deref(), Some("wrong password"));

        // Browser re-auth immediately focuses the browser button and dispatches ReauthBrowser.
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://sso.example.org".into(),
                user_id: "@alice:sso.example.org".into(),
                device_id: "DEV2".into(),
                kind: ReauthKind::Browser,
                client_id: Some("cid-1".into()),
            },
            reason: "Your session expired.".into(),
        });
        app.after_a_pause();
        type_text(&mut app, "ignored");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            commands.try_recv().unwrap(),
            MatrixCmd::ReauthBrowser
        ));
    }

    #[test]
    fn room_updates_keep_the_open_room_and_its_draft() {
        let (mut app, mut terminal) = drawn();
        app.rooms.clear();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Person, 2),
            summary("!c", "Gamma", RoomCategory::Invite, 0),
        ]));
        redraw(&mut app, &mut terminal);
        assert_eq!(app.rooms[app.active].id, "!a");
        app.open_room(1);
        type_text(&mut app, "draft");
        // The server reorders and renames; Beta moves to the front, Alpha disappears.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!b", "Beta renamed", RoomCategory::Favourite, 0),
            summary("!c", "Gamma", RoomCategory::Invite, 0),
            summary("!d", "Delta", RoomCategory::Room, 7),
        ]));
        assert_eq!(app.rooms[app.active].id, "!b");
        assert_eq!(app.rooms[app.active].name, "Beta renamed");
        assert_eq!(app.composer.text(), "draft");
        assert_eq!(app.rooms[2].unread, 7);
        redraw(&mut app, &mut terminal);
        find(&terminal, "Invites");

        // The open room vanishes: fall back to the first one without panicking.
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!d",
            "Delta",
            RoomCategory::Room,
            0,
        )]));
        assert_eq!(app.rooms[app.active].id, "!d");
        app.on_matrix(MatrixEvent::Rooms(Vec::new()));
        redraw(&mut app, &mut terminal);
    }

    /// An app connected to a fake worker, with two joined rooms and one invitation.
    fn connected() -> (
        App,
        Terminal<TestBackend>,
        tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
    ) {
        let (mut app, mut terminal) = drawn();
        let (handle, commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!i", "Invited", RoomCategory::Invite, 0),
        ]));
        redraw(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    fn drain(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            seen.push(command.describe());
        }
        seen
    }

    fn remote(id: &str, sender: &str, body: &str) -> Message {
        Message {
            id: id.into(),
            item: Some(ItemRef::Event(format!("$ev{id}"))),
            sender: sender.into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: body.into(),
            own: sender == "me",
            ..Message::default()
        }
    }

    fn timeline(app: &App, messages: Vec<Message>) -> MatrixEvent {
        MatrixEvent::Timeline {
            room_id: app.rooms[app.active].id.clone(),
            generation: app.generation,
            messages,
            reached_start: false,
            detached: None,
        }
    }

    #[test]
    fn timeline_requests_and_stale_updates() {
        let (mut app, mut terminal, mut commands) = connected();
        // The first room list opens the first room and asks for its history.
        let seen = drain(&mut commands);
        assert!(seen.contains(&"OpenRoom(!a)".to_owned()), "{seen:?}");

        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
        assert_eq!(app.rooms[0].messages.len(), 1);

        // An update from before the room switch must not land in the new room.
        let stale = timeline(&app, vec![remote("9", "ann", "late")]);
        app.open_room(1);
        assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));
        app.on_matrix(stale);
        assert!(app.rooms[1].messages.is_empty());
        // Same room id but an old generation is dropped too.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!b".into(),
            generation: app.generation - 1,
            messages: vec![remote("9", "ann", "late")],
            reached_start: false,
            detached: None,
        });
        assert!(app.rooms[1].messages.is_empty());
        redraw(&mut app, &mut terminal);
        find(&terminal, "Loading messages");
    }

    #[test]
    fn history_is_requested_once_until_it_arrives() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        redraw(&mut app, &mut terminal);
        app.after_draw();
        let seen = drain(&mut commands);
        assert_eq!(
            seen.iter().filter(|c| *c == "Paginate(!a)").count(),
            1,
            "{seen:?}"
        );
        // Done, more exists: the next draw at the top asks again.
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: false,
        });
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
        // The start of the room was reached: no more requests.
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: true,
        });
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    }

    /// A page of older messages that could not be loaded is not the start of the
    /// room (the worker said so before, and older history stayed out of reach until the
    /// room was opened again). The view says it could not load them, does not ask again
    /// at once (a server that is down would be asked over and over), and asks again once
    /// the sync is back, or by itself after a pause that grows. An empty room says it
    /// could not load its messages, not that it has none.
    #[test]
    fn a_failed_page_of_history_is_asked_again_and_never_reads_as_the_start() {
        let paginate = "Paginate(!a)".to_owned();
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&paginate));

        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        assert!(!app.timeline.reached_start && !app.timeline.loading_older);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&paginate), "not at once");
        find(&terminal, "could not");

        // The sync is back: asked again as soon as the top is on screen.
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&paginate));
        redraw(&mut app, &mut terminal);
        find(&terminal, "loading older messages");

        // It fails again: the second pause is longer than the first.
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        let failed = crate::time::Instant::now();
        app.older_retry_tick(failed + Duration::from_secs(14));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&paginate), "not before 15 s");
        app.older_retry_tick(failed + Duration::from_secs(16));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&paginate), "after 15 s");
        // Loaded at last: the next failure waits the first pause again.
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: false,
        });
        assert_eq!(app.timeline.older_failures, 0);
        assert_eq!(older_retry_pause(1), Duration::from_secs(5));
        assert_eq!(older_retry_pause(3), Duration::from_secs(45));
        assert_eq!(older_retry_pause(u8::MAX), Duration::from_secs(60));

        // An empty room whose messages could not be loaded.
        app.open_room(1);
        drain(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!b".into(),
            generation: app.generation,
            messages: Vec::new(),
            reached_start: false,
            detached: None,
        });
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&"Paginate(!b)".to_owned()));
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        redraw(&mut app, &mut terminal);
        find(&terminal, "Could not load the messages");
        assert!(
            !screen_text(&terminal).contains("No messages yet"),
            "an empty room it is not"
        );
    }

    /// On a phone the room list covers the chat: how far it is scrolled is only set right
    /// when it is drawn again. PageUp before that still ends at the oldest message.
    #[test]
    fn jump_to_the_oldest_and_page_up_under_the_room_list_end_at_the_oldest_message() {
        let (mut app, _, _commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        let messages: Vec<Message> = (0..80)
            .map(|n| remote(&n.to_string(), "ann", &format!("message no. {n}.")))
            .collect();
        app.on_matrix(timeline(&app, messages));
        redraw(&mut app, &mut terminal);
        find(&terminal, "message no. 79.");
        app.set_focus(Pane::Sidebar);
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("message no."));
        app.perform(Action::JumpToOldest);
        app.perform(Action::PageUp);
        app.set_focus(Pane::Composer);
        redraw(&mut app, &mut terminal);
        find(&terminal, "message no. 0.");
    }

    /// In a room with more than a screen of messages, older history that could not be
    /// loaded keeps its note while its place is on screen (the pause alone asks nothing
    /// there: scrolling up does), is asked for again once the sync is back, and its note
    /// is not drawn over newer messages once scrolled down.
    #[test]
    fn a_failed_page_in_a_full_room_keeps_its_note_and_is_asked_again_when_the_sync_is_back() {
        let paginate = "Paginate(!a)".to_owned();
        let (mut app, mut terminal, mut commands) = connected();
        let messages: Vec<Message> = (0..80)
            .map(|n| remote(&n.to_string(), "ann", &format!("message {n}")))
            .collect();
        app.on_matrix(timeline(&app, messages));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(app.timeline.view_full);
        drain(&mut commands);
        // Up to the oldest: asked for.
        app.perform(Action::JumpToOldest);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&paginate));
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        redraw(&mut app, &mut terminal);
        find(&terminal, "could not");

        // The pause is over: in a full view nothing is asked by itself, and the note stays.
        app.older_retry_tick(crate::time::Instant::now() + Duration::from_secs(6));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&paginate));
        find(&terminal, "could not");

        // The sync is back: asked again at once.
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&paginate));

        // It fails again; scrolled down to the newest, the note is not drawn.
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        app.perform(Action::JumpToNewest);
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("could not"));
    }

    /// The start of the room was reached, then the SDK cleared it and kept only its
    /// latest messages (a sync that missed some): the worker says so before the timeline
    /// that follows, which is not empty, and the app asks for older messages again. A
    /// reset of another room or opening is not this one's.
    #[test]
    fn a_reset_timeline_asks_for_older_messages_again() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages: vec![remote("1", "ann", "hello")],
            reached_start: true,
            detached: None,
        });
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

        // Not this opening's, nor this room's: nothing changes.
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation - 1,
        });
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!b".into(),
            generation: app.generation,
        });
        // A timeline short of the start alone says nothing of what was loaded.
        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
        assert!(app.timeline.reached_start);

        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation,
        });
        app.on_matrix(timeline(&app, vec![remote("9", "ann", "after the gap")]));
        assert!(!app.timeline.reached_start);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
        // And the start, once loaded again, is known again.
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: true,
        });
        assert!(app.timeline.reached_start);
    }

    /// A slice around an event that the SDK reloads is back to its first window: the
    /// reset forgets the end as well as the start, and the slice after it (whose
    /// flags the worker forgot too) leaves both unreached.
    #[test]
    fn a_reset_slice_around_an_event_forgets_its_end_too() {
        let (mut app, _terminal, _commands) = connected();
        let slice = |app: &App, reached_end: bool| {
            let mut event = detached_timeline(
                "!a",
                app.generation,
                "$5",
                None,
                reached_end,
                vec![remote("5", "ann", "the event")],
            );
            if let MatrixEvent::Timeline { reached_start, .. } = &mut event {
                *reached_start = reached_end;
            }
            event
        };
        app.on_matrix(slice(&app, true));
        assert!(app.timeline.detached);
        assert!(app.timeline.reached_start && app.timeline.reached_end);
        app.timeline.empty_batches = 3;
        app.timeline.empty_forward_batches = 2;
        app.timeline.loading_older = true;
        app.timeline.loading_newer = true;

        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation,
        });
        assert!(!app.timeline.reached_start && !app.timeline.reached_end);
        assert_eq!(app.timeline.empty_batches, 0);
        assert_eq!(app.timeline.empty_forward_batches, 0);
        assert!(!app.timeline.loading_older && !app.timeline.loading_newer);
        app.on_matrix(slice(&app, false));
        assert!(app.timeline.detached);
        assert!(!app.timeline.reached_start && !app.timeline.reached_end);
    }

    #[test]
    fn failed_pagination_stops_auto_fill_without_overflow_or_false_start() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
        let _ = drain(&mut commands);
        // Unfilled viewport auto-fills once on draw.
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
        assert!(app.timeline.loading_older);

        // Pagination error stops auto-fill without setting reached_start.
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        assert!(!app.timeline.loading_older);
        assert!(!app.timeline.reached_start);
        assert!(app.timeline.auto_fill_failed);

        // Drawing again MUST NOT auto-fill in a loop.
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

        // Explicit user retry (arming older pagination) sends Paginate; an empty answer
        // afterward does not overflow `empty_batches` and keeps auto-fill paused.
        app.timeline.older_armed = true;
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: false,
        });
        assert!(!app.timeline.reached_start);
        assert!(app.timeline.auto_fill_failed);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

        // Once a later retry actually grows the timeline, auto-fill re-arms cleanly.
        app.timeline.older_armed = true;
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
        app.on_matrix(timeline(
            &app,
            vec![remote("0", "ann", "older"), remote("1", "ann", "hello")],
        ));
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: false,
        });
        assert!(!app.timeline.auto_fill_failed);
    }

    #[test]
    fn selection_and_reply_follow_their_message_when_history_loads() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(timeline(
            &app,
            vec![remote("1", "ann", "first"), remote("2", "me", "second")],
        ));
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(0));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.compose_mode, ComposeMode::Reply(0));
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(1));

        // Older history arrives in front, with a system line mixed in, and the SDK's
        // read marker, which is not shown: nothing was unread when the room was
        // opened (see `unread` for the line that is shown when something was).
        let system = Message {
            id: "s".into(),
            kind: MsgKind::System,
            body: "ann joined".into(),
            ..Message::default()
        };
        let marker = Message {
            id: "m".into(),
            kind: MsgKind::ReadMarker,
            ..Message::default()
        };
        app.on_matrix(timeline(
            &app,
            vec![
                remote("0", "ann", "older"),
                system,
                remote("1", "ann", "first"),
                marker,
                remote("2", "me", "second"),
            ],
        ));
        assert_eq!(app.timeline.selected, Some(3));
        assert_eq!(app.compose_mode, ComposeMode::Reply(2));
        // Moving up skips the system line.
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(2));
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(0));

        // Send the reply: it names the right event and clears the draft.
        app.on_event(key(KeyCode::Esc));
        drain(&mut commands);
        type_text(&mut app, "**hi**");
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).contains(&"Send(!a)".to_owned()));
        assert!(app.composer.is_empty());
        assert_eq!(app.compose_mode, ComposeMode::Normal);

        // (EditLast edits our latest message.)
        app.perform(Action::EditLast);
        assert_eq!(app.composer.text(), "second");
        app.on_matrix(timeline(&app, vec![remote("0", "ann", "older")]));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.composer.is_empty());
    }

    /// Some apps leave the account's main key out of its recovery. The key opens the messages
    /// then, and this device is still not verified: without a word the user would enter it
    /// again and again.
    #[test]
    fn a_recovery_key_without_the_main_key_says_so() {
        for (recovered, more) in [(Recovered::All, false), (Recovered::NotTheMainKey, true)] {
            let (mut app, mut terminal, _commands) = connected();
            app.on_matrix(MatrixEvent::RecoverResult(Ok(recovered)));
            redraw(&mut app, &mut terminal);
            find(
                &terminal,
                if more {
                    "Unlocked, but verify this device too"
                } else {
                    "Encrypted history unlocked"
                },
            );
            let (note, _) = app.toast.as_ref().unwrap();
            assert_eq!(note.contains("does not hold your account's main key"), more);
        }
    }

    /// A note of more than a few words takes longer to read, also in a window where all of it
    /// fits.
    #[test]
    fn a_long_note_stays_longer_than_a_short_one() {
        let (mut app, mut terminal, _commands) = connected();
        let mut stays = |note: &str, seconds| {
            app.on_matrix(MatrixEvent::ActionFailed(note.into()));
            redraw(&mut app, &mut terminal);
            let (_, since) = app.toast.as_mut().unwrap();
            *since = Instant::now()
                .checked_sub(Duration::from_secs(seconds))
                .unwrap();
            app.on_tick();
            app.toast.is_some()
        };
        assert!(stays("Could not send: offline", 2));
        assert!(!stays("Could not send: offline", 4));
        let long = "@bob:example.org asks to verify you, but this device is not verified itself.";
        assert!(stays(long, 7));
        assert!(!stays(long, 9));
    }

    #[test]
    fn actions_become_commands_when_connected() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(timeline(
            &app,
            vec![remote("1", "ann", "theirs"), remote("2", "me", "mine")],
        ));
        drain(&mut commands);
        app.on_event(alt_up());
        app.on_event(key(KeyCode::Char('r')));
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Delete));
        // The reaction picker asks for the image packs, for their custom emoji.
        assert_eq!(
            drain(&mut commands),
            [
                "EnsureEmotePacks(has_room: true)",
                "ToggleReaction(!a)",
                "Redact(!a)"
            ]
        );
        // Nothing changes locally; the worker's next update shows the result.
        assert_eq!(app.rooms[0].messages.len(), 2);

        // Unknown commands are refused and the draft is kept.
        app.on_event(key(KeyCode::Esc));
        type_text(&mut app, "/nosuchcommand x");
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        assert_eq!(app.composer.text(), "/nosuchcommand x");
        assert!(app.toast.is_some());
        app.composer.take();

        // Typing notices and failures reach the screen.
        app.on_matrix(MatrixEvent::Typing {
            generation: app.generation,
            names: vec!["ann".into()],
        });
        app.on_matrix(MatrixEvent::ActionFailed("Could not send: offline".into()));
        redraw(&mut app, &mut terminal);
        find(&terminal, "ann is typing");
        find(&terminal, "Could not send: offline");

        // Invitations: no sending, but accept and decline work by click.
        app.open_room(2);
        drain(&mut commands);
        type_text(&mut app, "hello");
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "Accept");
        app.on_event(click(col, row));
        assert_eq!(drain(&mut commands), ["Join(!i)"]);
        // Once joined, its history is requested.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!i", "Invited", RoomCategory::Room, 0),
        ]));
        assert!(drain(&mut commands).contains(&"OpenRoom(!i)".to_owned()));
    }

    #[test]
    fn links_open_by_click_and_key() {
        let (mut app, mut terminal) = drawn();
        let last = app.rooms[0].messages.len() - 1;
        app.rooms[0].messages[last].html =
            Some("see <a href=\"https://example.org/x\">the page</a> now".into());
        app.timeline_rev += 1;
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "the page");
        app.on_event(click(col + 2, row));
        assert_eq!(
            app.toast.as_ref().unwrap().0,
            "Opening https://example.org/x"
        );
        assert_eq!(app.timeline.selected, Some(last));
        // Clicking beside the link selects the message without opening anything.
        app.on_event(key(KeyCode::Esc));
        app.toast = None;
        app.on_event(click(col - 3, row));
        assert!(app.toast.is_none());
        assert_eq!(app.timeline.selected, Some(last));
        app.on_event(key(KeyCode::Char('o')));
        assert_eq!(
            app.toast.as_ref().unwrap().0,
            "Opening https://example.org/x"
        );
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        assert_eq!(
            app.toast.as_ref().unwrap().0,
            "Nothing to open in this message"
        );
    }

    #[test]
    fn view_stays_put_when_messages_arrive_while_reading_history() {
        let (mut app, mut terminal, _commands) = connected();
        let many = |n: usize| -> Vec<Message> {
            (0..n)
                .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
                .collect()
        };
        app.on_matrix(timeline(&app, many(60)));
        redraw(&mut app, &mut terminal);
        // Scroll up, note what is at the top of the view.
        app.timeline.scroll = 20;
        redraw(&mut app, &mut terminal);
        let before = format!("{}", terminal.backend());
        app.on_matrix(timeline(&app, many(63)));
        redraw(&mut app, &mut terminal);
        assert_eq!(format!("{}", terminal.backend()), before);
        // At the bottom, new messages are shown as they arrive.
        app.timeline.scroll = 0;
        app.on_matrix(timeline(&app, many(64)));
        redraw(&mut app, &mut terminal);
        find(&terminal, "message 63");
    }

    #[test]
    fn typing_notices_and_retry() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        type_text(&mut app, "he");
        // One notice for a burst of typing, not one per key.
        assert_eq!(drain(&mut commands), ["Typing(!a, true)"]);
        // Commands are not announced as typing.
        app.composer.take();
        app.on_event(key(KeyCode::Char('/')));
        assert_eq!(drain(&mut commands), ["Typing(!a, false)"]);
        app.composer.take();
        type_text(&mut app, "hello");
        drain(&mut commands);
        // Switching rooms stops the notice in the room we leave.
        app.open_room(1);
        assert!(drain(&mut commands).contains(&"Typing(!a, false)".to_owned()));
        // Sending stops it too.
        type_text(&mut app, "x");
        app.on_event(key(KeyCode::Enter));
        let seen = drain(&mut commands);
        // Stored before it goes, and it stays the stored draft until the send queue
        // holds the message.
        assert_eq!(
            seen[seen.len() - 3..],
            ["SaveDraft(!b, 1 bytes)", "Send(!b)", "Typing(!b, false)"],
            "{seen:?}"
        );
        assert_eq!(
            seen.iter()
                .filter(|seen| seen.starts_with("SaveDraft"))
                .count(),
            1
        );

        // A failed message offers retry on Enter and discard on Delete.
        let mut failed = remote("9", "me", "did not go");
        failed.state = SendState::Failed;
        failed.item = Some(ItemRef::Transaction("txn1".into()));
        app.on_matrix(timeline(&app, vec![failed]));
        drain(&mut commands);
        app.on_event(key(KeyCode::Up));
        redraw(&mut app, &mut terminal);
        find(&terminal, "try again");
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Delete));
        // Discarded, its text comes back into the composer.
        assert_eq!(drain(&mut commands)[..2], ["Retry(!b)", "Redact(!b)"]);
        assert_eq!(app.composer.text(), "did not go");
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        app.composer.take();
        app.on_event(key(KeyCode::Esc));
        drain(&mut commands);

        // Switched off in the config: no notices at all.
        app.typing_notices = false;
        type_text(&mut app, "quiet");
        assert!(drain(&mut commands).is_empty());
    }

    /// Others see "typing" only for what the user types: not when a discarded message
    /// comes back, not for a waiting draft while the user scrolls, not for the draft
    /// another room brings along. The next key typed is typing again.
    #[test]
    fn only_what_is_typed_tells_the_room_we_are_typing() {
        let (mut app, mut terminal, mut commands) = connected();
        let typing = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            drain(commands)
                .into_iter()
                .filter(|seen| seen.starts_with("Typing"))
                .collect::<Vec<_>>()
        };
        let mut failed = remote("9", "me", "did not go");
        failed.state = SendState::Failed;
        failed.item = Some(ItemRef::Transaction("txn1".into()));
        app.on_matrix(timeline(&app, vec![failed]));
        drain(&mut commands);
        app.on_event(key(KeyCode::Up));
        redraw(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Delete));
        assert_eq!(app.composer.text(), "did not go");
        assert_eq!(typing(&mut commands), Vec::<String>::new());

        // Long after, a scroll while the draft waits.
        app.typing_sent = None;
        app.on_event(InputEvent::Scroll {
            column: 0,
            row: 0,
            lines: -1,
        });
        assert_eq!(typing(&mut commands), Vec::<String>::new());

        // Typed on: typing.
        app.perform(Action::Focus(Pane::Composer));
        app.on_event(key(KeyCode::Char('!')));
        assert_eq!(typing(&mut commands), ["Typing(!a, true)"]);

        // The next room has a draft of its own: it comes along, and is no typing there.
        app.rooms[1].draft = "waiting in beta".to_owned();
        app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
        assert_eq!(app.room_id().as_deref(), Some("!b"));
        assert_eq!(app.composer.text(), "waiting in beta");
        assert_eq!(typing(&mut commands), ["Typing(!a, false)"]);
    }

    /// Esc on a command written over a draft (kept aside meanwhile), or on an
    /// `/upload` command, brings the draft back: put back, not typed, so no typing
    /// notice. Before, the room was told we were typing.
    #[test]
    fn a_draft_back_from_a_command_given_up_is_no_typing() {
        let (mut app, _terminal, mut commands) = connected();
        let typing = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            drain(commands)
                .into_iter()
                .filter(|seen| seen.starts_with("Typing"))
                .collect::<Vec<_>>()
        };
        app.perform(Action::Focus(Pane::Composer));
        app.composer.set_text("real draft");
        app.stash_draft_for_command("/topic ");
        assert_eq!(app.composer.text(), "/topic ");
        app.typing_sent = None;
        drain(&mut commands);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "real draft");
        assert_eq!(typing(&mut commands), Vec::<String>::new());

        app.composer.set_text("/upload ");
        app.attach
            .merge_stashed_draft(("!a".to_owned(), None), "caption words".to_owned());
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "caption words");
        assert_eq!(typing(&mut commands), Vec::<String>::new());
    }

    /// A send of ours whose file was lost (a reload of the page in the browser): the
    /// status line offers no "try again", Enter does not try it again but says what
    /// works, and Del discards it, as any message that was not sent.
    #[test]
    fn a_lost_send_is_discarded_not_tried_again() {
        let (mut app, mut terminal, mut commands) = connected();
        let mut lost = remote("9", "me", "clip.mp4");
        lost.state = SendState::Failed;
        lost.item = Some(ItemRef::Transaction("txn1".into()));
        lost.send_error =
            Some("the file was lost when the page reloaded. Discard this message, then attach the file again.".into());
        lost.send_lost = true;
        app.on_matrix(timeline(&app, vec![lost]));
        drain(&mut commands);
        app.on_event(key(KeyCode::Up));
        redraw(&mut app, &mut terminal);
        let screen = format!("{}", terminal.backend());
        let status = screen.lines().last().unwrap();
        assert!(!status.contains("try again"), "{status}");
        assert!(status.contains("Del discard"), "{status}");
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty(), "nothing tried again");
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        let toast = app
            .toast
            .as_ref()
            .map(|(text, _)| text.as_str())
            .unwrap_or("");
        assert!(
            toast.starts_with("Not sent: the file was lost")
                && toast.ends_with("Discard this message, then attach the file again."),
            "{toast}"
        );
        app.on_event(key(KeyCode::Delete));
        assert_eq!(drain(&mut commands), ["Redact(!a)"]);
    }

    /// Discard (Del) on a message of ours that was not sent takes it out of the
    /// send queue and puts its text back into the composer, above what is there. Before,
    /// one click lost it. A message that went out is deleted as before.
    #[test]
    fn a_discarded_message_that_was_not_sent_comes_back_into_the_composer() {
        let (mut app, _terminal, mut commands) = connected();
        let mut failed = remote("9", "me", "the words I wrote");
        failed.state = SendState::Failed;
        failed.item = Some(ItemRef::Transaction("txn1".into()));
        let mut waiting = remote("10", "me", "waves");
        waiting.kind = MsgKind::Emote;
        waiting.state = SendState::Sending;
        waiting.item = Some(ItemRef::Transaction("txn2".into()));
        app.on_matrix(timeline(&app, vec![failed, waiting]));
        type_text(&mut app, "since");
        drain(&mut commands);
        app.timeline.selected = Some(0);
        app.perform(Action::Delete);
        assert_eq!(
            drain(&mut commands),
            ["Redact(!a)", "SaveDraft(!a, 24 bytes)"]
        );
        assert_eq!(app.composer.text(), "the words I wrote\n\nsince");
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| text == "Discarded: the text is back in the composer")
        );

        app.composer.take();
        app.timeline.selected = Some(1);
        app.perform(Action::Delete);
        assert_eq!(app.composer.text(), "/me waves");

        // Sent: deleted, nothing comes back.
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(timeline(&app, vec![remote("11", "me", "out there")]));
        drain(&mut commands);
        app.timeline.selected = Some(0);
        app.perform(Action::Delete);
        assert_eq!(drain(&mut commands), ["Redact(!a)"]);
        assert_eq!(app.composer.text(), "");
    }

    /// Discarded, a message of ours that was not sent comes back as it would be typed
    /// again: a notice as `/notice`, text that began with `/` escaped (else `//quit`,
    /// sent as the text "/quit", would come back as the command). A picture, a sticker
    /// or a poll puts nothing into the composer (what stands for them there is no
    /// message), and Del again on the same one, before the timeline shows it gone, puts
    /// nothing back a second time.
    #[test]
    fn a_discarded_message_comes_back_only_as_it_would_be_typed_again() {
        let unsent = |id: &str, body: &str| {
            let mut message = remote(id, "me", body);
            message.state = SendState::Failed;
            message.item = Some(ItemRef::Transaction(format!("txn{id}")));
            message
        };
        let picture = |sticker: bool| crate::model::ImageInfo {
            key: String::new(),
            source: crate::model::ImageSource::Demo,
            name: "photo.png".into(),
            caption: None,
            dimensions: None,
            size: None,
            mime: None,
            sticker,
            blurhash: None,
            animated: None,
        };
        let mut notice = unsent("1", "Heads up");
        notice.kind = MsgKind::Notice;
        let slash = unsent("2", "/quit");
        let mut image = unsent("3", "🖼  photo.png");
        image.image = Some(picture(false));
        let mut sticker = unsent("4", "[sticker] wave");
        sticker.image = Some(picture(true));
        let mut poll = unsent("5", "Lunch?\n1. Pizza\n2. Soup");
        poll.poll = Some(crate::model::PollInfo::default());
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(timeline(&app, vec![notice, slash, image, sticker, poll]));
        drain(&mut commands);
        let discard = |app: &mut App, index: usize| {
            app.timeline.selected = Some(index);
            app.perform(Action::Delete);
            app.composer.take()
        };

        assert_eq!(discard(&mut app, 0), "/notice Heads up");
        assert_eq!(discard(&mut app, 1), "//quit");
        for index in 2..5 {
            app.toast = None;
            assert_eq!(discard(&mut app, index), "", "{index}");
            assert!(app.toast.is_none(), "{index}");
        }
        assert_eq!(
            drain(&mut commands)
                .iter()
                .filter(|command| command.starts_with("Redact"))
                .count(),
            5
        );

        // Del twice on one (its text, back, changed meanwhile): deleted again, its text
        // back once. Not again above what it became.
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(timeline(&app, vec![unsent("6", "the words I wrote")]));
        drain(&mut commands);
        app.timeline.selected = Some(0);
        app.perform(Action::Delete);
        assert_eq!(app.composer.text(), "the words I wrote");
        app.composer.set_text("the words I wrote, and more");
        app.perform(Action::Delete);
        assert_eq!(app.composer.text(), "the words I wrote, and more");
        assert_eq!(
            drain(&mut commands),
            ["Redact(!a)", "SaveDraft(!a, 17 bytes)", "Redact(!a)"]
        );
    }

    /// A change of ours that could not be sent, on our own message or someone else's
    /// (our reaction, our deletion as a moderator): Enter tries it again and Del throws
    /// it away, not the reason popup nor the "only your own" toast; the status line
    /// names what Del throws away.
    #[test]
    fn failed_changes_are_tried_again_or_discarded() {
        let (mut app, mut terminal, mut commands) = connected();
        let mut edited = remote("1", "me", "Fixed the typo");
        edited.edited = true;
        edited.edit_error = Some("not allowed in this room".into());
        let mut reacted = remote("2", "ann", "Ship it");
        reacted.reactions = vec![Reaction {
            key: "👍".into(),
            count: 1,
            own: true,
            failed: true,
        }];
        let mut deleted = remote("3", "ann", "Message deleted");
        deleted.kind = MsgKind::Redacted;
        deleted.delete_error = Some("not allowed in this room".into());
        let mut both = remote("4", "me", "Two things");
        both.edit_error = Some("not allowed in this room".into());
        both.reactions = reacted.reactions.clone();
        app.on_matrix(timeline(&app, vec![edited, reacted, deleted, both]));
        // Someone else's message would ask for a reason here.
        app.rooms[app.active].power.can_redact_other = true;
        drain(&mut commands);
        app.on_event(key(KeyCode::Up));
        for (index, hint) in [
            (3, "discard"),
            (2, "keep message"),
            (1, "remove reaction"),
            (0, "discard edit"),
        ] {
            app.timeline.selected = Some(index);
            redraw(&mut app, &mut terminal);
            let screen = format!("{}", terminal.backend());
            let status = screen.lines().last().unwrap();
            assert!(status.contains("try again"), "{status}");
            assert!(status.contains(&format!("Del {hint}")), "{status}");
            app.on_event(key(KeyCode::Enter));
            app.on_event(key(KeyCode::Delete));
            assert_eq!(
                drain(&mut commands),
                ["Retry(!a)", "Discard(!a)"],
                "{index}"
            );
            assert!(app.modal.is_none(), "no reason popup");
            assert!(app.toast.is_none(), "no toast");
            assert_eq!(app.compose_mode, ComposeMode::Normal);
        }
        // Once nothing failed, Del on someone else's message asks for a reason again.
        app.rooms[app.active].messages[1].reactions[0].failed = false;
        app.timeline.selected = Some(1);
        app.on_event(key(KeyCode::Delete));
        assert!(app.modal.is_some());
        assert!(drain(&mut commands).is_empty());
    }

    /// Draws a frame and runs what follows a draw, like the event loop does.
    fn frame(app: &mut App, terminal: &mut Terminal<TestBackend>) {
        redraw(app, terminal);
        app.after_draw();
    }

    fn marked_read(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> usize {
        drain(commands)
            .iter()
            .filter(|c| c.starts_with("MarkRead"))
            .count()
    }

    #[test]
    fn read_receipts_only_for_what_was_really_seen() {
        let (mut app, mut terminal, mut commands) = connected();
        let many = |n: usize| -> Vec<Message> {
            (0..n)
                .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
                .collect()
        };
        app.timeline.reached_start = true;
        drain(&mut commands);

        // Arriving alone marks nothing; being drawn at the newest message does, once.
        app.on_matrix(timeline(&app, many(50)));
        assert_eq!(marked_read(&mut commands), 0);
        frame(&mut app, &mut terminal);
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 1);
        // The same messages again (a profile loaded, a reaction): nothing new to mark.
        app.on_matrix(timeline(&app, many(50)));
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 0);

        // Not while a popup covers the messages...
        app.on_event(key(KeyCode::F(1)));
        app.on_matrix(timeline(&app, many(51)));
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 0);
        // ...but as soon as it is closed.
        app.on_event(key(KeyCode::Esc));
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 1);

        // Not while the terminal window is in the background.
        app.on_event(InputEvent::FocusLost);
        app.on_matrix(timeline(&app, many(52)));
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 0);
        app.on_event(InputEvent::FocusGained);
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 1);

        // Not while reading older messages; yes after scrolling back down.
        app.on_event(key(KeyCode::PageUp));
        frame(&mut app, &mut terminal);
        app.on_matrix(timeline(&app, many(53)));
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 0);
        app.on_event(key(KeyCode::PageDown));
        app.on_event(key(KeyCode::PageDown));
        frame(&mut app, &mut terminal);
        assert_eq!(marked_read(&mut commands), 1);

        // Not when the room list hides the messages in a narrow window.
        let mut narrow = Terminal::new(TestBackend::new(50, 20)).unwrap();
        app.on_event(alt('1'));
        app.on_matrix(timeline(&app, many(54)));
        frame(&mut app, &mut narrow);
        assert_eq!(marked_read(&mut commands), 0);
    }

    #[test]
    fn history_loading_cannot_spin() {
        let (mut app, mut terminal, mut commands) = connected();
        let paginations = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            drain(commands)
                .iter()
                .filter(|c| c.starts_with("Paginate"))
                .count()
        };
        let generation = app.generation;
        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
        drain(&mut commands);
        // A view that is not full keeps asking, but gives up when requests bring
        // nothing to show.
        let mut asked = 0;
        for _ in 0..20 {
            frame(&mut app, &mut terminal);
            asked += paginations(&mut commands);
            app.on_matrix(MatrixEvent::Paginated {
                generation,
                reached_start: false,
            });
        }
        assert_eq!(asked, 5);
        // The user scrolling up asks once more.
        app.on_event(key(KeyCode::PageUp));
        frame(&mut app, &mut terminal);
        assert_eq!(paginations(&mut commands), 1);
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });

        // A full view asks only when the user scrolls to the top.
        let many: Vec<Message> = (0..80)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect();
        app.on_matrix(timeline(&app, many.clone()));
        for _ in 0..5 {
            frame(&mut app, &mut terminal);
        }
        assert_eq!(paginations(&mut commands), 0);
        app.timeline.scroll = usize::MAX / 2;
        app.timeline.older_armed = true;
        frame(&mut app, &mut terminal);
        assert_eq!(paginations(&mut commands), 1);
        // Finishing does not start the next one by itself, even at the top.
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        for _ in 0..5 {
            frame(&mut app, &mut terminal);
        }
        assert_eq!(paginations(&mut commands), 0);

        // A snapshot that contains the start of the room ends all loading.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: many,
            reached_start: true,
            detached: None,
        });
        app.on_event(key(KeyCode::PageUp));
        frame(&mut app, &mut terminal);
        assert_eq!(paginations(&mut commands), 0);
    }

    #[test]
    fn editing_keeps_the_draft_and_the_message_kind() {
        let (mut app, _terminal, mut commands) = connected();
        let mut emote = remote("2", "me", "waves");
        emote.kind = MsgKind::Emote;
        app.on_matrix(timeline(&app, vec![remote("1", "ann", "hi"), emote]));
        type_text(&mut app, "my draft");
        app.on_event(key(KeyCode::Up));
        drain(&mut commands);
        app.on_event(key(KeyCode::Char('e')));
        // An action is edited as an action, and editing is not announced as typing.
        assert_eq!(app.composer.text(), "/me waves");
        type_text(&mut app, "!");
        assert!(!drain(&mut commands).iter().any(|c| c.contains("true")));
        app.on_event(key(KeyCode::Backspace));
        // Cancelling brings the draft back.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "my draft");
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        // So does sending the edit.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('e')));
        type_text(&mut app, " again");
        drain(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).contains(&"Edit(!a)".to_owned()));
        assert_eq!(app.composer.text(), "my draft");
    }

    #[test]
    fn selection_never_lands_on_system_lines_and_clicks_do_not_yank_the_view() {
        let (mut app, mut terminal, _commands) = connected();
        let system = |id: &str| Message {
            id: id.into(),
            kind: MsgKind::System,
            body: "bob joined".into(),
            ..Message::default()
        };
        let mut messages: Vec<Message> = (0..60)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect();
        messages.push(system("s1"));
        app.on_matrix(timeline(&app, messages));
        redraw(&mut app, &mut terminal);

        // End / jump to newest picks the newest real message, not the system line.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::End));
        assert_eq!(app.timeline.selected, Some(59));

        // Reading older messages, a click on the pane's empty area or a system line
        // focuses it without scrolling back to the bottom.
        app.on_event(key(KeyCode::Esc));
        app.timeline.scroll = 30;
        redraw(&mut app, &mut terminal);
        let before = app.timeline.scroll;
        app.on_event(click(app.screen.width - 3, 0));
        assert_eq!(app.focus, Pane::Timeline);
        redraw(&mut app, &mut terminal);
        assert_eq!(app.timeline.scroll, before);
    }

    #[test]
    fn a_real_room_is_preferred_over_an_invitation_at_startup() {
        let (mut app, _terminal) = drawn();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        // The invitation arrives first, the joined room a moment later.
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!i",
            "Invited",
            RoomCategory::Invite,
            0,
        )]));
        assert_eq!(app.rooms[app.active].id, "!i");
        type_text(&mut app, "typed early");
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!a", "Alpha", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!a");
        assert!(drain(&mut commands).contains(&"OpenRoom(!a)".to_owned()));
        // What was typed meanwhile is not lost.
        assert_eq!(app.composer.text(), "typed early");
        // An invitation the user opened themselves stays open.
        app.open_room(0);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!i");
    }

    #[test]
    fn auto_switch_from_pending_restores_draft_and_clears_when_empty() {
        let (mut app, _terminal) = drawn();
        let (handle, _commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        // Two pending rooms arrive; the first is auto-opened.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!i");
        // If the second room has a draft and becomes joined, auto-switching to it
        // restores that draft instead of leaving it stranded on Room::draft.
        app.rooms[1].draft = "for k".to_owned();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!k");
        assert_eq!(app.composer.text(), "for k");
        assert!(app.rooms[app.active].draft.is_empty());

        // When early text was typed AND the auto-opened room already has its own draft,
        // both are merged into the composer (existing draft first, blank line, typed text)
        // so leaving and returning to the room loses neither.
        app.rooms.clear();
        app.composer.set_text("");
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!i");
        type_text(&mut app, "typed early");
        app.rooms[1].draft = "for k".to_owned();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
            summary("!other", "Other", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!k");
        assert_eq!(app.composer.text(), "for k\n\ntyped early");
        assert!(app.rooms[app.active].draft.is_empty());
        // Leaving `!k` and coming back preserves both texts.
        app.open_room(2);
        assert_eq!(app.rooms[app.active].id, "!other");
        assert_eq!(app.rooms[1].draft, "for k\n\ntyped early");
        app.open_room(1);
        assert_eq!(app.composer.text(), "for k\n\ntyped early");

        // If the sole auto-opened pending invite vanishes, stale composer text is cleared.
        app.rooms.clear();
        app.composer.set_text("");
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!i",
            "Invited",
            RoomCategory::Invite,
            0,
        )]));
        assert_eq!(app.rooms[app.active].id, "!i");
        type_text(&mut app, "stale text");
        app.on_matrix(MatrixEvent::Rooms(vec![]));
        assert!(app.rooms.is_empty());
        assert!(
            app.composer.is_empty(),
            "vanishing auto-opened pending room must clear the composer"
        );
    }

    #[test]
    fn merge_saved_draft_preserves_cursor_toast_marks_and_slash_commands() {
        // 1. Cursor stays at `draft.len() + 2 + old_cursor`, toast is shown, and an
        //    accepted mention in the typed text resolves at its shifted offset rather
        //    than binding to the same word in the saved draft.
        let (mut app, _terminal) = drawn();
        let (handle, _commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        type_text(&mut app, "ping Alice now");
        app.complete.marks.push(
            crate::complete::MentionMark::user("Alice", "@alice:example.org").with_at(Some(5)),
        );
        // Move cursor left 4 bytes (" now") so old_cursor = 10 ("ping Alice| now").
        for _ in 0..4 {
            app.on_event(key(KeyCode::Left));
        }
        assert_eq!(app.composer.cursor(), 10);
        app.rooms[1].draft = "Alice said hi".to_owned();
        app.toast = None;

        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!k");
        assert_eq!(app.composer.text(), "Alice said hi\n\nping Alice now");
        assert_eq!(app.composer.cursor(), "Alice said hi".len() + 2 + 10);
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("saved draft")),
            "expected merge toast, got {:?}",
            app.toast.as_ref().map(|(m, _)| m)
        );
        let outgoing = app.format_outgoing(app.composer.text());
        let Outgoing::Text {
            html: Some(html),
            mentions: Some(mentions),
            ..
        } = outgoing
        else {
            panic!("expected linked mention, got {outgoing:?}");
        };
        assert!(mentions.user_ids.iter().any(|u| u == "@alice:example.org"));
        assert!(
            html.contains("<p>Alice said hi</p>")
                && html.contains(
                    "ping <a href=\"https://matrix.to/#/@alice:example.org\">Alice</a> now"
                ),
            "accepted mention must resolve in typed part, got: {html}"
        );

        // 2a. An unanchored (`at: None`) mark in typed text must bind to the typed part,
        //     not to an earlier matching word in the draft part.
        app.rooms.clear();
        app.composer.set_text("");
        app.clear_completion_marks();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        type_text(&mut app, "tell Alice");
        app.complete.marks.push(crate::complete::MentionMark::user(
            "Alice",
            "@alice:example.org",
        ));
        app.rooms[1].draft = "Alice said hi".to_owned();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
        ]));
        let Outgoing::Text {
            html: Some(html), ..
        } = app.format_outgoing(app.composer.text())
        else {
            panic!("expected html");
        };
        assert!(
            html.contains("<p>Alice said hi</p>")
                && html
                    .contains("tell <a href=\"https://matrix.to/#/@alice:example.org\">Alice</a>"),
            "unanchored typed mark must not bind into draft part, got: {html}"
        );

        // 2b. A stale unanchored (`at: None`) mark whose needle is only in the draft part
        //     must NOT bind to the draft part.
        app.rooms.clear();
        app.composer.set_text("");
        app.clear_completion_marks();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        type_text(&mut app, "tell Bob");
        app.complete.marks.push(crate::complete::MentionMark::user(
            "Alice",
            "@alice:example.org",
        ));
        app.rooms[1].draft = "Alice said hi".to_owned();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
        ]));
        let outgoing = app.format_outgoing(app.composer.text());
        let Outgoing::Text { mentions, .. } = outgoing else {
            panic!("expected text, got {outgoing:?}");
        };
        assert!(
            mentions.is_none(),
            "stale typed mark must not bind to draft part, got {mentions:?}"
        );

        // 3a. A typed `/command` (room command `/help`) keeps the saved draft aside, runs
        //     normally on Enter, and restores the saved draft afterwards.
        app.rooms.clear();
        app.composer.set_text("");
        app.clear_completion_marks();
        app.help_open = false;
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        type_text(&mut app, "/help");
        app.rooms[1].draft = "remember milk".to_owned();
        app.toast = None;
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.composer.text(), "/help");
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("aside")),
            "expected aside toast, got {:?}",
            app.toast.as_ref().map(|(m, _)| m)
        );
        app.perform(Action::Send);
        assert!(app.help_open, "/help command must execute");
        assert_eq!(app.composer.text(), "remember milk");

        // 3b. A typed `/me` command with a stored draft keeps the stored draft aside,
        //     sends only the emote, restores the draft, and never wipes the store.
        let (mut app, _terminal) = drawn();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        type_text(&mut app, "/me waves");
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!a",
            "Alpha",
            RoomCategory::Room,
            0,
        )]));
        app.on_matrix(MatrixEvent::Draft {
            room_id: "!a".into(),
            thread: None,
            text: "keep me".into(),
        });
        assert_eq!(app.composer.text(), "/me waves");
        app.save_idle_draft(Duration::ZERO);
        let cmds = drain(&mut commands);
        assert!(
            !cmds.iter().any(|c| c.starts_with("SaveDraft")),
            "idle save must not overwrite stored draft with /command: {cmds:?}"
        );
        app.on_event(key(KeyCode::Enter));
        let mut sent_emote = false;
        let mut cleared_draft = false;
        while let Ok(cmd) = commands.try_recv() {
            match cmd {
                MatrixCmd::Send {
                    message: Outgoing::Emote { plain, .. },
                    ..
                } => {
                    assert_eq!(plain, "waves");
                    sent_emote = true;
                }
                MatrixCmd::SaveDraft { text, .. } if text.is_empty() => {
                    cleared_draft = true;
                }
                _ => {}
            }
        }
        assert!(sent_emote, "/me waves must send as an emote");
        assert!(
            !cleared_draft,
            "sending /me must not forget the aside draft"
        );
        assert_eq!(app.composer.text(), "keep me");

        // 3c. Pressing Esc on a carried `/command` cancels it and restores the aside draft.
        let (mut app, _terminal) = drawn();
        let (handle, _commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        type_text(&mut app, "/join #later");
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!a",
            "Alpha",
            RoomCategory::Room,
            0,
        )]));
        app.on_matrix(MatrixEvent::Draft {
            room_id: "!a".into(),
            thread: None,
            text: "back on esc".into(),
        });
        assert_eq!(app.composer.text(), "/join #later");
        app.on_event(key(KeyCode::Esc));
        assert!(!app.chat_closed);
        assert_eq!(app.composer.text(), "back on esc");
    }

    #[test]
    fn aside_draft_marks_stay_with_aside_draft_not_command() {
        let (mut app, _terminal) = drawn();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Knock, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!i");
        // Suppose `!k` already had an in-memory draft with a mention mark for Alice.
        app.rooms[1].draft = "ping Alice".to_owned();
        app.complete.marks.push(
            crate::complete::MentionMark::user("Alice", "@alice:example.org").with_at(Some(5)),
        );
        app.save_room_marks("!k");

        // User is on pending `!i` and types a `/me` command mentioning "Alice" as plain text.
        type_text(&mut app, "/me waves at Alice");
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!k", "Knocked", RoomCategory::Room, 0),
            summary("!other", "Other", RoomCategory::Room, 0),
        ]));
        assert_eq!(app.rooms[app.active].id, "!k");
        assert_eq!(app.composer.text(), "/me waves at Alice");

        // Leave `!k` and come back: the aside draft's mention mark must NOT attach to `/me`.
        app.open_room(2);
        app.open_room(1);
        assert_eq!(app.composer.text(), "/me waves at Alice");
        let Outgoing::Emote { mentions, .. } = app.format_outgoing(app.composer.text()) else {
            panic!("expected emote");
        };
        assert!(
            mentions.is_none(),
            "aside draft's mention marks must not land on the command: {mentions:?}"
        );

        // Sending `/me waves at Alice` sends no mention and restores "ping Alice" WITH its mark.
        let _ = drain(&mut commands);
        app.perform(Action::Send);
        let mut emote_mentions = None;
        while let Ok(cmd) = commands.try_recv() {
            if let MatrixCmd::Send {
                message: Outgoing::Emote { mentions, .. },
                ..
            } = cmd
            {
                emote_mentions = Some(mentions);
            }
        }
        assert!(
            matches!(emote_mentions, Some(None)),
            "expected emote with no mentions, got {emote_mentions:?}"
        );
        assert_eq!(app.composer.text(), "ping Alice");
        let Outgoing::Text {
            html: Some(html),
            mentions: Some(restored_mentions),
            ..
        } = app.format_outgoing(app.composer.text())
        else {
            panic!("restored aside draft must keep its mention mark");
        };
        assert!(
            restored_mentions
                .user_ids
                .iter()
                .any(|u| u == "@alice:example.org")
        );
        assert!(
            html.contains("<a href=\"https://matrix.to/#/@alice:example.org\">Alice</a>"),
            "{html}"
        );
    }

    #[test]
    fn theme_file_changes_are_picked_up() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-themes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config {
            theme: "generated".into(),
            ..Config::default()
        };
        // The generator has not run yet: the app starts on the default theme.
        let mut app = App::new(&config, dir.clone(), None);
        assert_eq!(app.theme.name, DEFAULT_THEME);
        let rev = app.theme_rev;

        std::fs::write(
            dir.join("generated.toml"),
            "[palette]\nprimary = \"#010203\"\n",
        )
        .unwrap();
        app.reload_theme();
        assert_eq!(app.theme.name, "generated");
        assert!(app.theme_rev > rev);
        assert_eq!(
            app.theme.style(crate::theme::Role::BorderFocused).fg,
            Some(app.theme.color(1, 2, 3))
        );

        // New colours under the same name are applied; a broken file keeps the old
        // theme and says so.
        std::fs::write(
            dir.join("generated.toml"),
            "[palette]\nprimary = \"#040506\"\n",
        )
        .unwrap();
        app.reload_theme();
        assert_eq!(
            app.theme.style(crate::theme::Role::BorderFocused).fg,
            Some(app.theme.color(4, 5, 6))
        );
        // The theme vanishing for a moment (a generator rewriting it) is not an error.
        app.toast = None;
        std::fs::remove_file(dir.join("generated.toml")).unwrap();
        app.reload_theme();
        assert!(app.toast.is_none());
        assert_eq!(app.theme.name, "generated");

        // A changed `theme` setting in the config file is followed.
        // Lives next to the themes directory, not inside it.
        let config_file = dir.with_extension("config.toml");
        std::fs::write(&config_file, "theme = \"terminal\"\n").unwrap();
        app.set_config_file(&config_file);
        app.reload_theme();
        assert_eq!(app.theme.name, "terminal");
        // F3 moves on from the theme in use, and finds newly written themes.
        std::fs::write(dir.join("zz-new.toml"), "[palette]\n").unwrap();
        app.perform(Action::CycleTheme);
        assert_eq!(app.theme.name, "zz-new");
        std::fs::write(&config_file, "theme = \"generated\"\n").unwrap();
        app.reload_theme();
        std::fs::write(
            dir.join("generated.toml"),
            "[palette]\nprimary = \"#040506\"\n",
        )
        .unwrap();
        app.reload_theme();
        assert_eq!(app.theme.name, "generated");

        app.toast = None;
        std::fs::write(dir.join("generated.toml"), "[palette\n").unwrap();
        app.reload_theme();
        assert_eq!(
            app.theme.style(crate::theme::Role::BorderFocused).fg,
            Some(app.theme.color(4, 5, 6))
        );
        assert!(app.toast.is_some());
        let _ = std::fs::remove_file(config_file);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn paired_themes_follow_scheme_changes_and_f3_updates_active_slot() {
        let nanos = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-theme-pair-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        let names =
            Theme::available(&crate::storage::FsStorage::default().with_themes(&themes_dir));
        let dark_name = names
            .iter()
            .find(|n| *n != "terminal")
            .cloned()
            .expect("built-in non-terminal theme");
        let light_name = names
            .iter()
            .find(|n| *n != "terminal" && *n != &dark_name)
            .cloned()
            .expect("second built-in theme");

        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            format!("theme = \"terminal\"\ntheme_dark = \"{dark_name}\"\ntheme_light = \"{light_name}\"\n"),
        )
        .unwrap();
        let cfg = Config::load(&file).unwrap();

        let mut app = App::new_in_scheme(
            &cfg,
            themes_in(themes_dir),
            test_probes(),
            None,
            ColorScheme::Dark,
        );
        app.set_config_file(&file);
        assert_eq!(app.color_scheme, ColorScheme::Dark);
        assert_eq!(app.theme.name, dark_name);
        assert_eq!(app.wanted_theme, dark_name);

        // Live switch to Light picks the paired light theme.
        app.dirty = false;
        app.on_color_scheme(ColorScheme::Light);
        assert_eq!(app.color_scheme, ColorScheme::Light);
        assert_eq!(app.theme.name, light_name);
        assert!(app.dirty);

        // F3 / Setting::Theme updates only the active Light slot, preserving Dark and base.
        app.step_theme(1);
        let updated_light = app.theme.name.clone();
        assert_ne!(updated_light, light_name);
        let saved = Config::load(&file).unwrap();
        assert_eq!(saved.theme, "terminal");
        assert_eq!(saved.theme_dark.as_deref(), Some(dark_name.as_str()));
        assert_eq!(saved.theme_light.as_deref(), Some(updated_light.as_str()));

        // Live switches bounce cleanly between dark_name and updated_light.
        app.on_color_scheme(ColorScheme::Dark);
        assert_eq!(app.theme.name, dark_name);
        app.on_color_scheme(ColorScheme::Light);
        assert_eq!(app.theme.name, updated_light);

        // The theme of the other scheme, or the pair alone, changes: what a browser's page
        // keeps for its next start follows, so the revision moves with the theme in use
        // staying.
        let (rev, kept) = (app.theme_rev(), app.page_colors_in(ColorScheme::Dark));
        app.step_slot_theme(ColorScheme::Dark, 1);
        assert_eq!(app.theme.name, updated_light);
        assert_ne!(app.page_colors_in(ColorScheme::Dark), kept);
        assert!(app.theme_rev() > rev);
        let rev = app.theme_rev();
        app.base_theme = updated_light.clone();
        app.toggle_theme_pairing();
        assert!(!app.has_theme_pair());
        assert_eq!(app.theme.name, updated_light);
        assert!(app.theme_rev() > rev);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unpaired_theme_ignores_live_scheme_changes() {
        let nanos = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-theme-unpaired-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        let file = dir.join("config.toml");

        std::fs::write(&file, "theme = \"terminal\"\n").unwrap();
        let cfg = Config::load(&file).unwrap();
        let mut term_app = App::new_in_scheme(
            &cfg,
            themes_in(themes_dir.clone()),
            test_probes(),
            None,
            ColorScheme::Dark,
        );
        term_app.set_config_file(&file);
        assert_eq!(term_app.theme.name, "terminal");
        term_app.on_color_scheme(ColorScheme::Light);
        assert_eq!(term_app.color_scheme, ColorScheme::Light);
        assert_eq!(term_app.theme.name, "terminal");
        assert_eq!(term_app.wanted_theme, "terminal");

        // What a browser's page keeps for its next start: the theme on screen for the
        // scheme it is in, for the other one the theme that would take over.
        let colors = |name: &str| Theme::builtin(name).unwrap().page_colors();
        let mut page_app = App::new_in_scheme(
            &Config::default(),
            themes_in(themes_dir.clone()),
            test_probes(),
            None,
            ColorScheme::Dark,
        );
        for scheme in [ColorScheme::Dark, ColorScheme::Light, ColorScheme::Dark] {
            page_app.on_color_scheme(scheme);
            let kept = |scheme| page_app.page_colors_in(scheme);
            assert_eq!(kept(ColorScheme::Dark), Some(colors(DEFAULT_THEME)));
            assert_eq!(kept(ColorScheme::Light), Some(colors(DEFAULT_LIGHT_THEME)));
            assert_eq!(kept(scheme), Some(page_app.page_colors()));
        }
        // One theme for both, and one that cannot be read.
        page_app.base_theme = DEFAULT_LIGHT_THEME.to_owned();
        page_app.set_theme(DEFAULT_LIGHT_THEME);
        for scheme in [ColorScheme::Dark, ColorScheme::Light] {
            let kept = page_app.page_colors_in(scheme);
            assert_eq!(kept, Some(colors(DEFAULT_LIGHT_THEME)));
        }
        page_app.theme_light = Some("not there".to_owned());
        assert_eq!(page_app.page_colors_in(ColorScheme::Light), None);

        // A generator theme name that has not been written yet keeps waiting across scheme switches
        // and still writes to `theme` when cycled while unpaired.
        let gen_file = dir.join("gen.toml");
        std::fs::write(&gen_file, "theme = \"generated\"\n").unwrap();
        let gen_cfg = Config::load(&gen_file).unwrap();
        let mut gen_app = App::new_in_scheme(
            &gen_cfg,
            themes_in(themes_dir),
            test_probes(),
            None,
            ColorScheme::Dark,
        );
        gen_app.set_config_file(&gen_file);
        assert_eq!(gen_app.wanted_theme, "generated");
        gen_app.on_color_scheme(ColorScheme::Light);
        assert_eq!(gen_app.wanted_theme, "generated");
        gen_app.step_theme(1);
        let reloaded = Config::load(&gen_file).unwrap();
        assert_eq!(reloaded.theme, gen_app.wanted_theme);
        assert!(reloaded.theme_dark.is_none());
        // From a name not in the list, F3 lands on the first theme, rat-dark; chosen while
        // light, it is kept with `theme_light` (else it would turn into rat-light).
        assert_eq!(gen_app.wanted_theme, DEFAULT_THEME);
        assert_eq!(reloaded.theme_light.as_deref(), Some(DEFAULT_THEME));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rat_dark_turns_into_rat_light_in_light_mode_unless_told_otherwise() {
        let nanos = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-theme-default-pair-{}-{nanos}",
            std::process::id()
        ));
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        let app_for = |config: &str, scheme: ColorScheme| {
            let file = dir.join("config.toml");
            std::fs::write(&file, config).unwrap();
            let cfg = Config::load(&file).unwrap();
            let mut app = App::new_in_scheme(
                &cfg,
                themes_in(themes_dir.clone()),
                test_probes(),
                None,
                scheme,
            );
            app.set_config_file(&file);
            (app, file)
        };

        // Nothing said: rat-dark, and rat-light while light, also when it changes live.
        let (mut app, _) = app_for("", ColorScheme::Light);
        assert_eq!(app.theme.name, "rat-light");
        app.on_color_scheme(ColorScheme::Dark);
        assert_eq!(app.theme.name, "rat-dark");
        app.on_color_scheme(ColorScheme::Light);
        assert_eq!(app.theme.name, "rat-light");

        // rat-dark named: the same.
        let (app, _) = app_for("theme = \"rat-dark\"\n", ColorScheme::Light);
        assert_eq!(app.theme.name, "rat-light");

        // Another theme, or `theme_light`, wins.
        let (app, _) = app_for("theme = \"gruvbox-dark\"\n", ColorScheme::Light);
        assert_eq!(app.theme.name, "gruvbox-dark");
        let (app, _) = app_for("theme_light = \"solarized-light\"\n", ColorScheme::Light);
        assert_eq!(app.theme.name, "solarized-light");

        // rat-dark chosen while light stays, then and after a restart.
        let (mut app, file) = app_for("theme = \"nord\"\n", ColorScheme::Light);
        app.apply_theme("rat-dark".to_owned());
        assert_eq!(app.theme.name, "rat-dark");
        let saved = Config::load(&file).unwrap();
        assert_eq!(saved.theme, "rat-dark");
        assert_eq!(saved.theme_light.as_deref(), Some("rat-dark"));
        let cfg = Config::load(&file).unwrap();
        let again = App::new_in_scheme(
            &cfg,
            themes_in(themes_dir.clone()),
            test_probes(),
            None,
            ColorScheme::Light,
        );
        assert_eq!(again.theme.name, "rat-dark");

        // Chosen while dark, it pairs as before: nothing extra is saved.
        let (mut app, file) = app_for("theme = \"nord\"\n", ColorScheme::Dark);
        app.apply_theme("rat-dark".to_owned());
        assert!(Config::load(&file).unwrap().theme_light.is_none());
        app.on_color_scheme(ColorScheme::Light);
        assert_eq!(app.theme.name, "rat-light");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pane_jump_keys() {
        let (mut app, _) = drawn();
        app.on_event(key_mod(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(app.focus, Pane::Sidebar);
        app.on_event(key_mod(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(app.focus, Pane::Composer);
        app.on_event(key_mod(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(app.focus, Pane::Timeline);
        app.on_event(key_mod(KeyCode::Char('1'), KeyModifiers::ALT));
        assert_eq!(app.focus, Pane::Sidebar);
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.focus, Pane::Timeline);
        app.on_event(key(KeyCode::BackTab));
        assert_eq!(app.focus, Pane::Sidebar);
    }

    #[test]
    fn wheel_scrolls_the_pane_under_the_pointer_without_focusing_it() {
        let (mut app, mut terminal) = drawn();
        let (col, row) = find(&terminal, "Has anyone tried");
        app.on_event(mouse(MouseEventKind::ScrollUp, col, row));
        assert_eq!(app.timeline.scroll, WHEEL_LINES);
        assert_eq!(app.focus, Pane::Composer);
        // Drawing clamps the scroll to what exists.
        redraw(&mut app, &mut terminal);
        assert_eq!(app.timeline.scroll, 0);
    }

    #[test]
    fn dragging_the_splitter_resizes_the_sidebar() {
        let (mut app, mut terminal) = drawn();
        let edge = app.sidebar.width - 1;
        app.on_event(click(edge, 5));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 34, 5));
        assert_eq!(app.sidebar.width, 35);
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 2, 5));
        assert_eq!(app.sidebar.width, SIDEBAR_MIN);
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 99, 5));
        assert_eq!(app.sidebar.width, 50);
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 99, 5));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 20, 5));
        assert_eq!(app.sidebar.width, 50);
        redraw(&mut app, &mut terminal);
    }

    #[test]
    fn clicking_a_reaction_toggles_it() {
        let (mut app, terminal) = drawn();
        let (col, row) = find(&terminal, "👍 2");
        app.on_event(click(col, row));
        let reaction = &app.rooms[0].messages[1].reactions[0];
        assert_eq!((reaction.count, reaction.own), (3, true));
    }

    /// The setting that removes the metadata of pictures: off until it is turned on, kept
    /// in the configuration, and named for what it does in the menu and the palette.
    #[test]
    fn removing_picture_metadata_is_off_until_it_is_turned_on() {
        let file = std::env::temp_dir().join(format!(
            "matrix-rat-metadata-setting-{}.toml",
            std::process::id()
        ));
        std::fs::write(&file, "# mine\nmouse = false\n").unwrap();
        let started = || {
            let config = Config::load(&file).unwrap();
            let mut app = App::new(&config, std::path::PathBuf::new(), None);
            app.set_config_file(&file);
            app
        };
        let mut app = started();
        let setting = Setting::RemovePictureMetadata;
        assert_eq!(app.setting_value(setting), "off");
        assert_eq!(setting.kind(), SettingKind::Switch);
        app.perform(Action::Setting(setting));
        assert_eq!(app.setting_value(setting), "on");
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("Remove picture metadata: on")
        );
        assert!(Config::load(&file).unwrap().remove_picture_metadata);
        assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));
        // The next start.
        let mut next = started();
        assert_eq!(next.setting_value(setting), "on");
        next.perform(Action::Setting(setting));
        assert!(!Config::load(&file).unwrap().remove_picture_metadata);

        // A value that is not understood: on, and said so. Turned off here, it is mended.
        std::fs::write(&file, "remove_picture_metadata = \"yes\"\n").unwrap();
        let mut wrong = started();
        assert_eq!(wrong.setting_value(setting), "on");
        assert_eq!(
            wrong.toast.as_ref().map(|(text, _)| text.as_str()),
            Some(
                "Config: the value of `remove_picture_metadata` is not understood; it counts \
                 as on"
            )
        );
        wrong.perform(Action::Setting(setting));
        let config = Config::load(&file).unwrap();
        assert!(!config.remove_picture_metadata && config.ignored.is_empty());
        let _ = std::fs::remove_file(&file);
    }

    /// The settings of the demo, open at `setting`, where everything can be changed: a
    /// theme for dark terminals, a page that records and plays, notifications allowed.
    fn at_setting(platform: Platform, setting: Setting) -> App {
        let mut app = App::demo();
        app.screen = Rect::new(0, 0, 110, 75);
        app.set_platform(platform);
        app.set_audio_formats(crate::audio::Formats::ALL);
        app.set_voice_recording_supported(true);
        app.on_notification_permission(crate::notify::NotificationPermission::Granted);
        app.theme_dark = Some(app.theme.name.clone());
        let menu = SettingsMenu::select_on(setting, app.has_theme_pair(), platform);
        assert_eq!(menu.current(), setting, "no row on {platform:?}");
        app.modal = Some(Modal::Settings(menu));
        app
    }

    /// The row of `setting` as it is drawn.
    fn setting_row(app: &mut App, setting: Setting) -> String {
        let (width, height) = (app.screen.width, app.screen.height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        redraw(app, &mut terminal);
        let index = Setting::ALL.iter().position(|s| *s == setting).unwrap();
        let rect = app.hits.rect_of(ui::hit::HitId::Setting(index, 0)).unwrap();
        let buffer = terminal.backend().buffer();
        rect.positions().map(|at| buffer[at].symbol()).collect()
    }

    /// Every setting there is, as what it says it is ([`Setting::kind`]): how its row is
    /// drawn, and what Enter, Space and the arrows do on it.
    #[test]
    fn every_setting_is_drawn_and_answers_its_keys_as_its_kind_says() {
        let settings = |app: &App| match &app.modal {
            Some(Modal::Settings(menu)) => {
                Some(menu.editing.as_ref().map(|text| text.as_str().to_owned()))
            }
            _ => None,
        };
        let mut seen = 0;
        for platform in [Platform::Terminal, Platform::Browser] {
            for setting in Setting::ALL {
                if !setting.available_on(platform) {
                    continue;
                }
                seen += 1;
                let at = format!("{setting:?} on {platform:?}");
                let pressed = |codes: &[KeyCode]| {
                    let mut app = at_setting(platform, setting);
                    for code in codes {
                        app.on_event(key(*code));
                    }
                    app
                };
                let row = |codes: &[KeyCode]| setting_row(&mut pressed(codes), setting);
                let value = |codes: &[KeyCode]| pressed(codes).setting_value(setting);
                let (enter, space) = (KeyCode::Enter, KeyCode::Char(' '));
                let (left, right) = (KeyCode::Left, KeyCode::Right);
                let first = value(&[]);
                match setting.kind() {
                    SettingKind::Switch => {
                        let on = |codes: &[KeyCode]| match (
                            row(codes).contains("● "),
                            row(codes).contains("○ "),
                        ) {
                            (true, false) => true,
                            (false, true) => false,
                            _ => panic!("{at}: {}", row(codes)),
                        };
                        // Goes through the browser and the server, which the demo has not
                        // (`app::push`).
                        if setting == Setting::PushWhenClosed {
                            assert!(!on(&[]));
                            continue;
                        }
                        for code in [enter, space, left] {
                            assert_ne!(on(&[code]), on(&[]), "{at}: {code:?}");
                            assert_eq!(value(&[code, code]), first, "{at}: {code:?}");
                            for codes in [&[][..], &[code][..]] {
                                // What is on says it in other words here.
                                let says = match setting {
                                    Setting::SearchHistory => "3 months",
                                    Setting::Notifications if platform.is_browser() => "allowed",
                                    _ => "on",
                                };
                                let says = if on(codes) { says } else { "off" };
                                assert_eq!(value(codes), says, "{at}: {codes:?}");
                            }
                        }
                    }
                    SettingKind::Choice => {
                        let drawn = row(&[]);
                        assert!(drawn.contains('◂') && drawn.contains('▸'), "{at}: {drawn}");
                        assert_ne!(value(&[right]), first, "{at}");
                        assert_eq!(value(&[right, left]), first, "{at}");
                        for code in [enter, space] {
                            // A number has no next one: only the arrows step it.
                            let next = match setting {
                                Setting::SidebarWidth | Setting::TextSize => first.clone(),
                                _ => value(&[right]),
                            };
                            assert_eq!(value(&[code]), next, "{at}: {code:?}");
                        }
                    }
                    SettingKind::Text(typed) => {
                        for code in [enter, space] {
                            let app = pressed(&[code]);
                            assert_eq!(settings(&app), Some(Some(app.setting_text(typed))), "{at}");
                        }
                        for code in [left, right] {
                            assert_eq!(settings(&pressed(&[code])), Some(None), "{at}");
                        }
                        // What is typed is that setting's and no other's.
                        let app = pressed(&[enter, KeyCode::Char('x'), enter]);
                        assert_eq!(settings(&app), Some(None), "{at}");
                        for other in Setting::ALL {
                            if let SettingKind::Text(other) = other.kind() {
                                let mut wanted = pressed(&[]).setting_text(other);
                                if other == typed {
                                    wanted.push('x');
                                }
                                assert_eq!(app.setting_text(other), wanted, "{at}: {other:?}");
                            }
                        }
                    }
                    kind @ (SettingKind::Page | SettingKind::State) => {
                        assert_eq!(first == "Enter to view", kind == SettingKind::Page, "{at}");
                        for code in [left, right] {
                            let app = pressed(&[code]);
                            assert_eq!(settings(&app), Some(None), "{at}: {code:?}");
                            assert!(app.toast.is_none(), "{at}: {code:?}");
                        }
                        for code in [enter, space] {
                            let app = pressed(&[code]);
                            match setting {
                                // There is no more to it than its row.
                                Setting::Connection => {
                                    assert_eq!(settings(&app), Some(None));
                                    assert!(app.toast.is_none());
                                }
                                // Or it is said why not: the demo has no account.
                                _ => assert!(
                                    settings(&app).is_none() || app.toast.is_some(),
                                    "{at}: {code:?}"
                                ),
                            }
                        }
                    }
                }
            }
        }
        // Each at least once, most on both.
        assert!(seen > Setting::ALL.len());
    }

    /// The same settings chosen in the palette: a value changes at once, the rest opens.
    #[test]
    fn every_setting_chosen_in_the_palette_does_what_its_kind_says() {
        for platform in [Platform::Terminal, Platform::Browser] {
            for setting in Setting::ALL {
                if !setting.available_on(platform) {
                    continue;
                }
                let at = format!("{setting:?} on {platform:?}");
                let mut app = at_setting(platform, setting);
                app.modal = None;
                let first = app.setting_value(setting);
                app.perform(Action::Setting(setting));
                let open = match &app.modal {
                    Some(Modal::Settings(menu)) => Some((menu.current(), menu.editing.is_some())),
                    _ => None,
                };
                match setting.kind() {
                    // What came of it is said later (`app::push`).
                    SettingKind::Switch if setting == Setting::PushWhenClosed => {}
                    SettingKind::Switch | SettingKind::Choice => {
                        assert_eq!(open, None, "{at}");
                        assert_ne!(app.setting_value(setting), first, "{at}");
                    }
                    SettingKind::Text(_) => assert_eq!(open, Some((setting, true)), "{at}"),
                    // Read in its row.
                    SettingKind::State if setting == Setting::Connection => {
                        assert_eq!(open, Some((setting, false)));
                    }
                    SettingKind::Page | SettingKind::State => {
                        assert_eq!(open, None, "{at}");
                        assert!(app.modal.is_some() || app.toast.is_some(), "{at}");
                    }
                }
            }
        }
    }

    /// What the file says is there from the start: with one that changes every setting,
    /// each says something else than without a file.
    #[test]
    fn every_setting_of_the_file_is_the_apps_from_the_start() {
        let started = |config: &Config, platform: Platform| {
            assert!(config.ignored.is_empty());
            let mut app = App::new_in_scheme(
                config,
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::NothingHere),
                None,
                ColorScheme::Dark,
            );
            app.set_platform(platform);
            app.set_audio_formats(crate::audio::Formats::ALL);
            app.set_voice_recording_supported(true);
            app.on_notification_permission(crate::notify::NotificationPermission::Granted);
            app
        };
        let changed = crate::config::EVERY_SETTING_CHANGED.replace("\"desktop\"", "\"off\"");
        let changed = Config::parse(&changed).unwrap();
        for platform in [Platform::Terminal, Platform::Browser] {
            let before = started(&Config::default(), platform);
            let after = started(&changed, platform);
            for setting in Setting::ALL {
                let of_the_file = match setting.kind() {
                    SettingKind::Switch | SettingKind::Choice | SettingKind::Text(_) => true,
                    SettingKind::Page | SettingKind::State => false,
                };
                if !of_the_file || !setting.available_on(platform) {
                    continue;
                }
                // Its row says what the server offers.
                if setting == Setting::PushWhenClosed {
                    assert_eq!((before.push.wanted, after.push.wanted), (false, true));
                    continue;
                }
                assert_ne!(
                    before.setting_value(setting),
                    after.setting_value(setting),
                    "{setting:?} on {platform:?}"
                );
            }
        }
    }

    #[test]
    fn settings_menu_by_keyboard_and_mouse() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "# mine\nsidebar_width = 30\n").unwrap();
        let (mut app, mut terminal) = drawn();
        app.set_config_file(&file);

        app.on_event(key(KeyCode::F(2)));
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        redraw(&mut app, &mut terminal);
        find(&terminal, "Appearance");
        // Theme is selected first: → picks the next one and saves it.
        let before = app.theme.name.clone();
        app.on_event(key(KeyCode::Right));
        assert_ne!(app.theme.name, before);
        assert_eq!(Config::load(&file).unwrap().theme, app.theme.name);
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.theme.name, before);

        // Slot rows start hidden behind "Follow dark/light", so Down skips straight to width.
        find(&terminal, "Follow dark/light");
        assert!(!format!("{}", terminal.backend()).contains("Dark theme"));
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.setting_value(Setting::ThemePairing), "off");
        app.on_event(key(KeyCode::Down));
        assert_eq!(
            app.sidebar.width,
            app.setting_value(Setting::SidebarWidth)
                .parse::<u16>()
                .unwrap()
        );
        app.on_event(key(KeyCode::Up));

        // Enabling pairing reveals Dark theme and Light theme slots.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.setting_value(Setting::ThemePairing), "on");
        redraw(&mut app, &mut terminal);
        find(&terminal, "Dark theme");
        find(&terminal, "Light theme");

        // Dark theme and Light theme slots cycle through (unset) + themes and clean
        // up config keys when returned to (unset) or when Follow dark/light is turned off.
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.setting_value(Setting::ThemeDark), "(unset)");
        app.on_event(key(KeyCode::Right));
        assert_ne!(app.setting_value(Setting::ThemeDark), "(unset)");
        assert!(Config::load(&file).unwrap().theme_dark.is_some());
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.setting_value(Setting::ThemeDark), "(unset)");
        assert!(Config::load(&file).unwrap().theme_dark.is_none());
        app.on_event(key(KeyCode::Right));
        assert!(Config::load(&file).unwrap().theme_dark.is_some());

        app.on_event(key(KeyCode::Down));
        assert_eq!(app.setting_value(Setting::ThemeLight), "(unset)");
        app.on_event(key(KeyCode::Right));
        assert_ne!(app.setting_value(Setting::ThemeLight), "(unset)");
        assert!(Config::load(&file).unwrap().theme_light.is_some());
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.setting_value(Setting::ThemeLight), "(unset)");
        assert!(Config::load(&file).unwrap().theme_light.is_none());

        // Turning Follow dark/light off removes configured slot keys, restores base Theme,
        // and hides the two slot rows again.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char(' ')));
        assert_eq!(app.setting_value(Setting::ThemePairing), "off");
        assert_eq!(app.theme.name, before);
        assert!(Config::load(&file).unwrap().theme_dark.is_none());
        redraw(&mut app, &mut terminal);
        assert!(!format!("{}", terminal.backend()).contains("Dark theme"));

        // Width, then the switches.
        app.on_event(key(KeyCode::Down));
        let width = app.sidebar.width;
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.sidebar.width, width + 2);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.sidebar.width, width + 2);
        // Room previews: a second line per room in the list.
        app.on_event(key(KeyCode::Down));
        let rows = app.sidebar_rows().len();
        app.on_event(key(KeyCode::Enter));
        assert!(app.room_previews);
        assert!(app.sidebar_rows().len() > rows);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.sidebar_rows().len(), rows);
        // The rooms bar: off, and on again.
        app.on_event(key(KeyCode::Down));
        assert!(app.rooms_bar);
        app.on_event(key(KeyCode::Enter));
        assert!(!app.rooms_bar);
        assert!(!Config::load(&file).unwrap().rooms_bar);
        app.on_event(key(KeyCode::Enter));
        assert!(app.rooms_bar);
        // Link previews: off, unencrypted rooms, all rooms, round; arrows go both ways.
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.link_previews, crate::config::LinkPreviews::Unencrypted);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.link_previews, crate::config::LinkPreviews::All);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.link_previews, crate::config::LinkPreviews::All);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
        // Date style: 16 Dec, 16.12.25, 2025-12-16, 12/16/25, off, round; arrows go
        // both ways; the file has it.
        {
            use crate::dates::DateStyle;
            app.on_event(key(KeyCode::Down));
            assert_eq!(app.date_style, DateStyle::DayMonth);
            app.on_event(key(KeyCode::Enter));
            assert_eq!(app.date_style, DateStyle::Dotted);
            assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::Dotted);
            app.on_event(key(KeyCode::Right));
            app.on_event(key(KeyCode::Right));
            app.on_event(key(KeyCode::Right));
            assert_eq!(app.date_style, DateStyle::Off);
            assert_eq!(app.setting_value(Setting::DateStyle), "off");
            app.on_event(key(KeyCode::Right));
            assert_eq!(app.date_style, DateStyle::DayMonth);
            app.on_event(key(KeyCode::Left));
            assert_eq!(app.date_style, DateStyle::Off);
            assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::Off);
            app.on_event(key(KeyCode::Right));
            assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::DayMonth);
        }
        // Skin tone sits right under Date style in Appearance and saves live.
        {
            use crate::emoji::SkinTone;
            app.on_event(key(KeyCode::Down));
            assert_eq!(app.skin_tone, SkinTone::Default);
            assert_eq!(app.setting_value(Setting::SkinTone), "👋 Default");
            app.on_event(key(KeyCode::Enter));
            assert_eq!(app.skin_tone, SkinTone::Light);
            assert_eq!(app.setting_value(Setting::SkinTone), "👋🏻 Light");
            assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Light);
            app.on_event(key(KeyCode::Left));
            assert_eq!(app.skin_tone, SkinTone::Default);
            assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Default);
        }
        // Big emoji: on, off, on again.
        app.on_event(key(KeyCode::Down));
        assert!(app.big_emoji);
        app.on_event(key(KeyCode::Enter));
        assert!(!app.big_emoji);
        assert_eq!(app.setting_value(Setting::BigEmoji), "off");
        assert!(!Config::load(&file).unwrap().big_emoji);
        app.on_event(key(KeyCode::Char(' ')));
        assert!(app.big_emoji);
        assert!(Config::load(&file).unwrap().big_emoji);
        // Animated pictures: auto, on click, off, round.
        {
            use crate::config::AnimatedImages;
            app.on_event(key(KeyCode::Down));
            assert_eq!(app.setting_value(Setting::AnimatedImages), "auto");
            app.on_event(key(KeyCode::Enter));
            assert_eq!(app.animated_images, AnimatedImages::Click);
            assert_eq!(app.setting_value(Setting::AnimatedImages), "on click");
            assert_eq!(
                Config::load(&file).unwrap().animated_images,
                AnimatedImages::Click
            );
            app.on_event(key(KeyCode::Right));
            assert_eq!(app.animated_images, AnimatedImages::Off);
            app.on_event(key(KeyCode::Right));
            assert_eq!(app.animated_images, AnimatedImages::Auto);
            app.on_event(key(KeyCode::Left));
            app.on_event(key(KeyCode::Right));
            assert_eq!(
                Config::load(&file).unwrap().animated_images,
                AnimatedImages::Auto
            );
        }
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(!app.mouse);
        app.on_event(key(KeyCode::Char(' ')));
        assert!(app.mouse);

        // By mouse: a click on a row flips its switch.
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "Read receipts");
        app.on_event(click(col, row));
        assert!(!app.read_receipts);
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "▸");
        let theme = app.theme.name.clone();
        app.on_event(click(col, row));
        assert_ne!(app.theme.name, theme);

        let saved = Config::load(&file).unwrap();
        assert_eq!(saved.sidebar_width, width + 2);
        assert!(saved.mouse && !saved.read_receipts);
        assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));

        // Logging out asks twice; the demo has no account, so it only says so. The
        // last rows are below the edge of a window this low: the menu scrolls to them.
        while !matches!(&app.modal, Some(Modal::Settings(menu)) if menu.current() == Setting::Logout)
        {
            app.on_event(key(KeyCode::Up));
        }
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "Log out");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        assert!(app.toast.is_some());

        // "Key bindings" opens the key-bindings editor; the backdrop closes popups.
        // (Up from "Log out": ignored users, key backup, sessions, encryption, profile,
        // what the app found, keys.)
        for _ in 0..7 {
            app.on_event(key(KeyCode::Up));
        }
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Keybinds(_))) && !app.help_open);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_event(key(KeyCode::F(2)));
        redraw(&mut app, &mut terminal);
        app.on_event(click(0, 0));
        assert!(app.modal.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ctrl_arrows_walk_through_the_rooms_from_anywhere() {
        let (mut app, mut terminal) = drawn();
        let order = app.visible_rooms();
        assert_eq!(app.active, order[0]);
        assert_eq!(app.focus, Pane::Composer);
        type_text(&mut app, "draft");
        app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
        assert_eq!(app.active, order[1]);
        assert_eq!(app.focus, Pane::Composer);
        assert!(app.composer.is_empty());
        // Back again: the draft waited in its room; the top wraps to the bottom.
        app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
        assert_eq!(app.composer.text(), "draft");
        app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
        assert_eq!(app.active, *order.last().unwrap());
        assert_eq!(app.cursor_room(), Some(app.active));
        // From the room list the focus stays in the list.
        app.on_event(key_mod(KeyCode::Char('1'), KeyModifiers::ALT));
        app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
        assert_eq!((app.active, app.focus), (order[0], Pane::Sidebar));
        redraw(&mut app, &mut terminal);
    }

    #[test]
    fn do_not_disturb_holds_every_notification_back_and_says_that_it_is_on() {
        use crate::matrix::Notice;
        use crate::notify::NotifyMode;
        let (mut app, mut terminal, _commands) = connected();
        let mut screen = |app: &mut App| {
            terminal.draw(|frame| ui::draw(frame, app)).unwrap();
            format!("{}", terminal.backend())
        };
        app.notify_mode = NotifyMode::Terminal;
        let notice = |highlight| {
            MatrixEvent::Notice(Notice {
                room_id: "!b".into(),
                room: "Beta".into(),
                sender: "ann".into(),
                body: "hello".into(),
                highlight,
                thread: None,
            })
        };
        // One is waiting when the switch is turned on: it is not shown later either.
        app.on_matrix(notice(false));
        assert_eq!(app.pending_notices.len(), 1);
        app.perform(Action::Setting(Setting::DoNotDisturb));
        assert!(app.do_not_disturb);
        assert!(app.pending_notices.is_empty());
        app.shown_notices.clear();
        app.on_matrix(notice(false));
        app.on_matrix(notice(true));
        assert!(app.pending_notices.is_empty());
        app.toast = None;
        assert!(screen(&mut app).contains("do not disturb"));

        // Off again: notifications come back, the mark goes.
        app.perform(Action::Setting(Setting::DoNotDisturb));
        app.shown_notices.clear();
        app.on_matrix(notice(false));
        assert_eq!(app.pending_notices.len(), 1);
        app.toast = None;
        assert!(!screen(&mut app).contains("do not disturb"));
    }

    /// A notification that comes some time after its message (its room's members were not
    /// known) is shown as any other. If the room's count was told meanwhile the user knows
    /// already: not a second time for the same message.
    #[test]
    fn a_late_notification_is_not_shown_again_for_what_the_count_has_told() {
        use crate::matrix::Notice;
        use crate::notify::NotifyMode;
        let (mut app, _terminal, _commands) = connected();
        app.notify_mode = NotifyMode::Terminal;
        app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
        let late = |body: &str| {
            MatrixEvent::LateNotice(Notice {
                room_id: "!b".into(),
                room: "Beta".into(),
                sender: "ann".into(),
                body: body.into(),
                highlight: false,
                thread: None,
            })
        };
        let counted = |count: u64| {
            let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
            beta.server_notifications = count;
            MatrixEvent::Rooms(vec![summary("!a", "Alpha", RoomCategory::Room, 0), beta])
        };
        let shown = |app: &mut App| -> Vec<String> {
            // (The pause of the room is over.)
            app.shown_notices.clear();
            let (notices, ..) = app.take_notices();
            notices.into_iter().map(|notice| notice.body).collect()
        };
        // The members came at once: the count that waits goes, the message is shown.
        app.on_matrix(counted(1));
        app.on_matrix(late("one"));
        app.release_count_notices(Duration::ZERO);
        assert_eq!(shown(&mut app), ["one"]);
        app.detailed_notices.clear();
        // They took their time, and the count was told.
        app.on_matrix(counted(2));
        app.release_count_notices(Duration::ZERO);
        assert_eq!(shown(&mut app), ["2 new messages"]);
        app.on_matrix(late("two"));
        assert_eq!(shown(&mut app), [""; 0]);
        // One more message came, and its count waits still.
        app.on_matrix(counted(3));
        app.on_matrix(late("three"));
        app.release_count_notices(Duration::ZERO);
        assert_eq!(shown(&mut app), ["three"]);
        // Do not disturb holds a late one back as well.
        app.counted_notices.clear();
        app.do_not_disturb = true;
        app.on_matrix(late("four"));
        assert_eq!(shown(&mut app), [""; 0]);
    }

    #[test]
    fn notifications_only_for_what_is_not_being_watched() {
        use crate::matrix::Notice;
        use crate::notify::NotifyMode;
        let (mut app, _terminal, _commands) = connected();
        app.notify_mode = NotifyMode::Terminal;
        let notice = |room: &str| {
            MatrixEvent::Notice(Notice {
                room_id: room.into(),
                room: "Beta".into(),
                sender: "ann".into(),
                body: "hello".into(),
                highlight: false,
                thread: None,
            })
        };
        // The open room, window focused: the message is on screen already.
        app.on_matrix(notice("!a"));
        assert!(app.pending_notices.is_empty());
        // Another room, or the same room with the window in the background.
        app.on_matrix(notice("!b"));
        app.on_event(InputEvent::FocusLost);
        app.on_matrix(notice("!a"));
        let (notices, mode, preview) = app.take_notices();
        assert_eq!(
            (notices.len(), mode, preview),
            (2, NotifyMode::Terminal, true)
        );
        assert!(app.pending_notices.is_empty());
        // A risen unread count is news too, shown after a short wait, once the
        // session has settled (right after login it is only the backlog arriving)...
        app.detailed_notices.clear();
        app.shown_notices.clear();
        app.session_started = Some(Instant::now());
        let mut early = summary("!b", "Beta", RoomCategory::Room, 1);
        early.server_notifications = 1;
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            early,
            summary("!i", "Invited", RoomCategory::Invite, 3),
        ]));
        app.release_count_notices(Duration::ZERO);
        assert!(app.pending_notices.is_empty());
        app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
        let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
        let rooms = |beta: &RoomSummary| {
            MatrixEvent::Rooms(vec![
                summary("!a", "Alpha", RoomCategory::Room, 0),
                beta.clone(),
                summary("!i", "Invited", RoomCategory::Invite, 3),
            ])
        };
        beta.notifications = 2;
        beta.server_notifications = 2;
        app.on_matrix(rooms(&beta));
        assert!(app.pending_notices.is_empty());
        app.release_count_notices(Duration::ZERO);
        let (notices, ..) = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            (notices[0].room.as_str(), notices[0].body.as_str()),
            ("Beta", "2 new messages")
        );
        // ...the same count again is not, and a detailed notice replaces the plain one.
        app.on_matrix(rooms(&beta));
        beta.server_notifications = 3;
        app.on_matrix(rooms(&beta));
        // (The per-room pause is over by then.)
        app.shown_notices.clear();
        app.on_matrix(notice("!b"));
        app.release_count_notices(Duration::ZERO);
        let (notices, ..) = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].body, "hello");
        // A busy room gets one notification per pause, a flood from many rooms is cut
        // short, and neither limit is reset by the event loop taking them.
        app.shown_notices.clear();
        for _ in 0..20 {
            app.on_matrix(notice("!b"));
            app.take_notices();
        }
        assert_eq!(app.shown_notices.len(), 1);
        let mut shown = 1;
        for n in 0..20 {
            app.on_matrix(notice(&format!("!room{n}")));
            shown += app.take_notices().0.len();
        }
        assert_eq!(shown, NOTICE_MOST);
        // Not while scrolled back or behind the help: then it is not on screen.
        app.shown_notices.clear();
        app.on_event(InputEvent::FocusGained);
        app.help_open = true;
        app.on_matrix(notice("!a"));
        assert_eq!(app.take_notices().0.len(), 1);
        app.help_open = false;
        // Logging out forgets what was waiting.
        app.shown_notices.clear();
        app.on_matrix(notice("!b"));
        app.reset_session();
        assert!(app.pending_notices.is_empty());
        app.on_matrix(rooms(&beta));
        assert!(app.rooms.is_empty());
        app.notify_mode = NotifyMode::Off;
        app.on_matrix(notice("!b"));
        assert!(app.pending_notices.is_empty());
    }

    #[test]
    fn opening_a_room_ends_its_notice_cooldown_without_lifting_burst_limit() {
        use crate::matrix::Notice;
        use crate::notify::NotifyMode;

        let make_notice = |room: &str, body: &str| {
            MatrixEvent::Notice(Notice {
                room_id: room.into(),
                room: room.into(),
                sender: "bob".into(),
                body: body.into(),
                highlight: false,
                thread: None,
            })
        };

        // 1. Explicit `open_room` clears that room's `NOTICE_PER_ROOM` cooldown while
        // keeping other rooms' cooldowns intact.
        let (mut app, _terminal, _commands) = connected();
        app.notify_mode = NotifyMode::Terminal;
        app.on_matrix(make_notice("!b", "first"));
        app.on_matrix(make_notice("!c", "other first"));
        assert_eq!(app.take_notices().0.len(), 2);
        // Immediate repeat for `!b` is suppressed by `NOTICE_PER_ROOM`.
        app.on_matrix(make_notice("!b", "blocked"));
        assert!(app.take_notices().0.is_empty());
        // Opening `!b` and moving back to `!a` ends `!b`'s per-room cooldown, not `!c`'s.
        app.open_room(1);
        app.open_room(0);
        app.on_matrix(make_notice("!b", "after open"));
        app.on_matrix(make_notice("!c", "still cooled"));
        let shown = app.take_notices().0;
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].room_id, "!b");
        assert_eq!(shown[0].body, "after open");
        // Without opening `!b` again, the next immediate message is back on cooldown.
        app.on_matrix(make_notice("!b", "blocked again"));
        assert!(app.take_notices().0.is_empty());

        // 2. Initial auto-open in `apply_rooms` (e.g. a notice arriving before the first
        // room list on a fresh/takeover session) ends that room's cooldown; a later
        // `Rooms` update keeping the same room open does NOT clear cooldown.
        let (mut fresh, _fresh_terminal) = drawn();
        let (handle, _fresh_commands) = MatrixHandle::for_test();
        fresh.rooms.clear();
        fresh.matrix = Some(handle);
        fresh.sync = Some(SyncStatus::Synced);
        fresh.notify_mode = NotifyMode::Terminal;
        fresh.window_focused = false;
        fresh.on_matrix(make_notice("!a", "before room list"));
        assert_eq!(fresh.take_notices().0.len(), 1);
        let room_list = || {
            MatrixEvent::Rooms(vec![
                summary("!a", "Alpha", RoomCategory::Room, 0),
                summary("!b", "Beta", RoomCategory::Room, 0),
            ])
        };
        fresh.on_matrix(room_list());
        assert_eq!(fresh.open_room_id(), Some("!a"));
        fresh.on_matrix(make_notice("!a", "new after auto-open"));
        let shown = fresh.take_notices().0;
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].body, "new after auto-open");
        // Subsequent room-list updates with `!a` still open must keep `!a` on cooldown.
        fresh.on_matrix(room_list());
        fresh.on_matrix(make_notice("!a", "rate limited"));
        assert!(fresh.take_notices().0.is_empty());

        // 3. Regaining focus while viewing `open_room_at_main_bottom` clears cooldown;
        // regaining focus while covered (help open) does not.
        fresh.help_open = true;
        fresh.on_event(InputEvent::FocusGained);
        fresh.on_event(InputEvent::FocusLost);
        fresh.help_open = false;
        fresh.on_matrix(make_notice("!a", "still blocked after covered focus"));
        assert!(fresh.take_notices().0.is_empty());
        fresh.on_event(InputEvent::FocusGained);
        fresh.on_event(InputEvent::FocusLost);
        fresh.on_matrix(make_notice("!a", "after seeing room"));
        assert_eq!(fresh.take_notices().0.len(), 1);

        // 3b. L5: clicking a notification for the already-open room while window_focused
        // is true dismisses the covering overlay AND clears `!a`'s cooldown.
        fresh.on_event(InputEvent::FocusGained);
        fresh.help_open = true;
        fresh.on_matrix(make_notice("!a", "covered notice"));
        assert_eq!(fresh.take_notices().0.len(), 1);
        fresh.on_matrix(MatrixEvent::NoticeClicked {
            room_id: "!a".to_owned(),
            event: None,
        });
        assert!(!fresh.help_open);
        // Re-cover immediately: because clicking the notice cleared `!a`'s cooldown, the
        // next notice for `!a` is NOT suppressed.
        fresh.help_open = true;
        fresh.on_matrix(make_notice("!a", "after notice click"));
        assert_eq!(fresh.take_notices().0.len(), 1);
        fresh.help_open = false;

        // 4. Opening a room NEVER weakens the global `NOTICE_MOST`/`NOTICE_WINDOW` cap.
        app.shown_notices.clear();
        for n in 0..NOTICE_MOST {
            app.on_matrix(make_notice("!b", &format!("burst {n}")));
            assert_eq!(app.take_notices().0.len(), 1, "notice {n} within burst cap");
            app.open_room(1);
            app.open_room(0);
        }
        assert_eq!(app.shown_notices.len(), NOTICE_MOST);
        // Even after opening `!b` (and even in a brand-new room `!d`), the global burst
        // cap still holds.
        app.on_matrix(make_notice("!b", "over cap same room"));
        app.on_matrix(make_notice("!d", "over cap other room"));
        assert!(app.take_notices().0.is_empty());
    }

    #[test]
    fn spaces_narrow_the_room_list() {
        use crate::matrix::SpaceSummary;
        let (mut app, mut terminal, _commands) = connected();
        let space = |id: &str, name: &str, level: u8, rooms: &[&str]| SpaceSummary {
            id: id.into(),
            name: name.into(),
            level,
            rooms: rooms.iter().map(|r| (*r).to_owned()).collect(),
            ..Default::default()
        };
        // No spaces: no header line, and the key says so.
        app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
        assert!(app.space.is_none() && app.toast.is_some());
        app.on_matrix(MatrixEvent::Spaces(vec![
            space("!work", "Work", 0, &["!team"]),
            space("!team", "Team", 1, &["!a"]),
            space("!fun", "Fun", 0, &["!b"]),
        ]));
        let names = |app: &App| -> Vec<String> {
            app.visible_rooms()
                .into_iter()
                .map(|i| app.rooms[i].name.clone())
                .collect()
        };
        assert_eq!(names(&app), ["Invited", "Alpha", "Beta"]);
        // A top-level space shows the rooms of the spaces inside it too; invitations
        // stay visible everywhere.
        app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
        assert_eq!(app.space_name().as_deref(), Some("Work"));
        assert_eq!(names(&app), ["Invited", "Alpha"]);
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "▸");
        // The arrow in the list steps on: Team, then Fun, then all rooms again.
        app.on_event(click(col, row));
        assert_eq!(app.space_name().as_deref(), Some("Work › Team"));
        app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
        assert_eq!(app.space_name().as_deref(), Some("Fun"));
        assert_eq!(names(&app), ["Invited", "Beta"]);
        app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
        assert!(app.space.is_none());
        // A space that disappears while selected gives the whole list back.
        app.select_space(Some(2));
        app.on_matrix(MatrixEvent::Spaces(vec![space(
            "!work",
            "Work",
            0,
            &["!a"],
        )]));
        assert!(app.space.is_none());
        assert_eq!(names(&app).len(), 3);

        // A space inside two others is listed twice; stepping still visits every
        // entry and comes back to all rooms, forwards and backwards.
        app.on_matrix(MatrixEvent::Spaces(vec![
            space("!one", "One", 0, &[]),
            space("!shared", "Shared", 1, &["!a"]),
            space("!two", "Two", 0, &[]),
            space("!shared", "Shared", 1, &["!a"]),
            space("!three", "Three", 0, &["!b"]),
        ]));
        let mut seen = Vec::new();
        for _ in 0..6 {
            app.perform(Action::SpaceNext);
            seen.push(app.space_name().unwrap_or_else(|| "All".into()));
        }
        assert_eq!(
            seen,
            ["One", "One › Shared", "Two", "Two › Shared", "Three", "All"]
        );
        app.perform(Action::SpacePrev);
        assert_eq!(app.space_name().as_deref(), Some("Three"));
        app.perform(Action::SpacePrev);
        assert_eq!(app.space_name().as_deref(), Some("Two › Shared"));
        // An update keeps that very entry selected, and an empty space says so.
        app.on_matrix(MatrixEvent::Spaces(vec![
            space("!one", "One", 0, &[]),
            space("!shared", "Shared", 1, &["!a"]),
            space("!two", "Two", 0, &[]),
            space("!shared", "Shared", 1, &["!a"]),
            space("!empty", "Empty", 0, &[]),
        ]));
        assert_eq!(app.space_name().as_deref(), Some("Two › Shared"));
        app.select_space(Some(4));
        app.rooms.retain(|room| !room.is_pending());
        redraw(&mut app, &mut terminal);
        find(&terminal, "no rooms here");

        // While all rooms are shown, an update leaves the cursor where it is.
        app.select_space(None);
        app.sidebar.cursor = 1;
        app.on_matrix(MatrixEvent::Spaces(vec![space("!one", "One", 0, &[])]));
        assert_eq!(app.sidebar.cursor, 1);
    }

    #[test]
    fn logging_out_needs_a_second_enter() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::F(2)));
        drain(&mut commands);
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Enter));
        let asked = |commands: &mut _| {
            let sent = drain(commands);
            matches!(sent.as_slice(), [catches, queued]
                if catches.contains("CatchesAfterLogout") && queued == "AskQueued")
        };
        assert!(asked(&mut commands));
        // Moving away withdraws the question.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(asked(&mut commands));
        app.is_seen();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Logout"]);
        assert!(app.modal.is_none());
        // The old session's rooms are gone at once, so nothing more is sent for them.
        assert!(app.rooms.is_empty());
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn clicking_in_the_draft_places_the_cursor() {
        let (mut app, mut terminal) = drawn();
        type_text(&mut app, "hello world");
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "hello world");
        app.on_event(click(col + 5, row));
        type_text(&mut app, ",");
        assert_eq!(app.composer.text(), "hello, world");
    }

    #[test]
    fn help_closes_on_backdrop_click_only() {
        let (mut app, mut terminal) = drawn();
        app.on_event(key(KeyCode::F(1)));
        redraw(&mut app, &mut terminal);
        app.on_event(click(50, 15));
        assert!(app.help_open);
        app.on_event(click(0, 0));
        assert!(!app.help_open);
    }

    #[test]
    fn themes_cycle_and_paste_goes_to_the_composer() {
        let (mut app, _) = drawn();
        let first = app.theme.name.clone();
        app.on_event(key(KeyCode::F(3)));
        assert_ne!(app.theme.name, first);
        for _ in 1..Theme::builtin_names().len() {
            app.on_event(key(KeyCode::F(3)));
        }
        assert_eq!(app.theme.name, first);

        app.on_event(alt_up());
        app.on_event(InputEvent::Paste("a\r\nb".into()));
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.composer.text(), "a\nb");
    }

    #[test]
    fn ctrl_c_clears_the_draft_and_ctrl_q_quits() {
        let (mut app, _) = drawn();
        type_text(&mut app, "draft");
        app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.composer.is_empty() && !app.should_quit);
        app.on_event(key_mod(KeyCode::Char('Q'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    #[test]
    fn desktop_notification_icons_tile_fetch_upgrade_invite_and_logout_wipe() {
        use crate::images::Decoded;
        use crate::notify::{NotifyIcon, NotifyMode};
        use crate::shell::terminal::icon_cache::IconCache;

        let (mut app, _terminal, mut commands) = connected();
        let _ = drain(&mut commands);
        let temp_dir = std::env::temp_dir().join(format!(
            "matrix-rat-app-notify-icons-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        // The shell's: it writes the files of the icons the app resolved.
        let cache = IconCache::new(temp_dir.clone());
        app.notify_mode = NotifyMode::Desktop;

        let mut beta = summary("!b", "#beta", RoomCategory::Room, 0);
        beta.avatar = Some("mxc://example.org/beta".into());
        let mut invite = summary("!i", "InviteRoom", RoomCategory::Invite, 0);
        invite.avatar = Some("mxc://example.org/invite".into());
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            beta,
            invite,
        ]));
        let _ = drain(&mut commands);

        let make_notice = |room_id: &str, room: &str| {
            MatrixEvent::Notice(crate::matrix::Notice {
                room_id: room_id.into(),
                room: room.into(),
                sender: "ann".into(),
                body: "hello".into(),
                highlight: false,
                thread: None,
            })
        };

        // 1. Joined room without cached avatar: immediate Tile + background FetchAvatar.
        app.on_matrix(make_notice("!b", "#beta"));
        let ready = app.take_notices_with_icons();
        assert_eq!(
            (ready.items.len(), ready.mode, ready.preview),
            (1, NotifyMode::Desktop, true)
        );
        assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'B', .. }));
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::FetchAvatar { url }) if url == "mxc://example.org/beta"
        ));
        assert!(drain(&mut commands).is_empty());
        let tile_path = cache.ensure_file(&ready.items[0].1, cache.epoch()).unwrap();
        assert!(tile_path.exists());

        // 2. Deliver avatar -> next notice uses the real Picture and writes PNG to cache.
        app.on_matrix(MatrixEvent::Avatar {
            url: "mxc://example.org/beta".into(),
            result: Ok(Decoded {
                pixels: std::sync::Arc::new(image::DynamicImage::new_rgba8(96, 96)),
                original: (96, 96),
                moves: false,
            }),
        });
        app.shown_notices.clear();
        app.on_matrix(make_notice("!b", "#beta"));
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), 1);
        assert!(matches!(
            &ready.items[0].1,
            NotifyIcon::Picture { key, .. } if key == "mxc://example.org/beta"
        ));
        let pic_path = cache.ensure_file(&ready.items[0].1, cache.epoch()).unwrap();
        assert!(pic_path.exists());

        // 3. Invitation room: never fetches avatar, uses letter tile only.
        app.shown_notices.clear();
        app.on_matrix(make_notice("!i", "InviteRoom"));
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), 1);
        assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'I', .. }));
        assert!(drain(&mut commands).is_empty());

        // 4. Logout: the shell is asked to clear the icon files (which also invalidates
        // the old epoch, see the shell's test).
        let _ = app.take_os_requests();
        app.reset_session();
        assert_eq!(app.take_os_requests(), [OsRequest::ClearNoticeIcons]);
        cache.clear();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn hidden_preview_and_terminal_mode_skip_icon_fetch() {
        use crate::notify::{NotifyIcon, NotifyMode};

        let (mut app, _terminal, mut commands) = connected();
        let _ = drain(&mut commands);

        let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
        beta.avatar = Some("mxc://example.org/never-fetch".into());
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            beta,
        ]));
        let _ = drain(&mut commands);

        let make_notice = || {
            MatrixEvent::Notice(crate::matrix::Notice {
                room_id: "!b".into(),
                room: "Beta".into(),
                sender: "ann".into(),
                body: "secret".into(),
                highlight: false,
                thread: None,
            })
        };

        // Preview off in Desktop mode: Generic icon, no FetchAvatar.
        app.notify_mode = NotifyMode::Desktop;
        app.notification_preview = false;
        app.on_matrix(make_notice());
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), 1);
        assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
        assert!(drain(&mut commands).is_empty());

        // Terminal mode even with preview on: Generic icon, no FetchAvatar.
        app.shown_notices.clear();
        app.notification_preview = true;
        app.notify_mode = NotifyMode::Terminal;
        app.on_matrix(make_notice());
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), 1);
        assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
        assert!(drain(&mut commands).is_empty());

        // `auto` is what the probes said it is here: the terminal's, as above...
        app.shown_notices.clear();
        app.notify_mode = NotifyMode::Auto;
        app.notify_auto = NotifyMode::Terminal;
        app.on_matrix(make_notice());
        let ready = app.take_notices_with_icons();
        assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
        assert!(drain(&mut commands).is_empty());
        // ...or the desktop's, whose notices show the room's picture: only now is it
        // asked for.
        app.shown_notices.clear();
        app.notify_auto = NotifyMode::Desktop;
        app.on_matrix(make_notice());
        let ready = app.take_notices_with_icons();
        assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'B', .. }));
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::FetchAvatar { url }) if url == "mxc://example.org/never-fetch"
        ));
    }

    #[test]
    fn login_and_reauth_inputs_edit_mid_text_and_place_cursor_by_click() {
        let (mut app, mut terminal, mut commands) = connected();
        let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
        let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

        app.open_modal(Modal::Login(LoginForm::new(None)));
        // Clear default "matrix.org", type multi-word text + grapheme, move & edit mid-string.
        app.on_event(ctrl('u'));
        type_text(&mut app, "one two👍🏽 three");
        app.on_event(ctrl_key(KeyCode::Left)); // before "three"
        app.on_event(key(KeyCode::Left)); // after 👍🏽
        app.on_event(key(KeyCode::Backspace)); // deletes whole 👍🏽
        app.on_event(ctrl('k')); // kills " three"
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Delete)); // deletes 'o'
        app.on_event(key(KeyCode::Char('O')));
        app.on_event(alt('f')); // after "One"
        app.on_event(key(KeyCode::Char('!')));
        match &app.modal {
            Some(Modal::Login(form)) => assert_eq!(form.homeserver, "One! two"),
            other => panic!("unexpected modal: {other:?}"),
        }

        // Render and click inside homeserver value rect and password value rect.
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "One! two");
        app.on_event(click(col + 4, row));
        app.on_event(key(KeyCode::Char('?')));
        match &app.modal {
            Some(Modal::Login(form)) => assert_eq!(form.homeserver, "One!? two"),
            other => panic!("unexpected modal: {other:?}"),
        }

        // Click "Password" label (HitId::Field(2)) then type password with skin-tone emoji.
        let (pw_label_col, pw_row) = find(&terminal, "Password");
        app.on_event(click(pw_label_col, pw_row));
        type_text(&mut app, "pa👍🏽ss");
        redraw(&mut app, &mut terminal);
        // Click third bullet (column 2 -> right before 👍🏽 in 1-col-per-grapheme masking).
        let (dots_col, dots_row) = find(&terminal, "•••••");
        app.on_event(click(dots_col + 2, dots_row));
        app.on_event(key(KeyCode::Delete));
        match &app.modal {
            Some(Modal::Login(form)) => {
                assert_eq!(form.password, "pass");
                assert!(!format!("{form:?}").contains("pass"));
            }
            other => panic!("unexpected modal: {other:?}"),
        }

        // Reauth keeps fixed identity, edits password, and take_string() preserves secret redaction.
        app.on_event(key(KeyCode::Esc));
        app.open_modal(Modal::Login(LoginForm::reauth(
            crate::matrix::ReauthTarget {
                homeserver: "https://matrix.example.org".into(),
                user_id: "@me:example.org".into(),
                device_id: "DEV".into(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            "Session expired".into(),
        )));
        type_text(&mut app, "alpha beta");
        app.on_event(ctrl('w')); // removes "beta"
        app.on_event(key(KeyCode::Char('X')));
        app.on_event(key(KeyCode::Enter));
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(sent.iter().any(|c| matches!(
            c,
            MatrixCmd::ReauthPassword { password } if password.as_str() == "alpha X"
        )));
        match &mut app.modal {
            Some(Modal::Login(form)) => {
                assert_eq!(form.password, "");
                form.busy = None;
            }
            other => panic!("unexpected modal: {other:?}"),
        }
        type_text(&mut app, "newsecret");
        match &app.modal {
            Some(Modal::Login(form)) => {
                assert_eq!(form.password, "newsecret");
                assert!(!format!("{form:?}").contains("newsecret"));
            }
            other => panic!("unexpected modal: {other:?}"),
        }
    }

    #[test]
    fn recovery_settings_download_dir_and_emoji_inputs_edit_and_click_to_place() {
        let (mut app, mut terminal, mut commands) = connected();
        let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
        let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

        // 1. RecoveryForm: mid-text edits, click-to-place, and secret kept after take_string().
        app.on_matrix(MatrixEvent::Recovery(
            crate::matrix::RecoveryStatus::NeedsKey,
        ));
        arm_recovery(&mut app);
        type_text(&mut app, "EsTj abcd");
        app.on_event(ctrl_key(KeyCode::Left));
        type_text(&mut app, "MID ");
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "EsTj MID abcd");
        app.on_event(click(col + 6, row)); // right on 'I' in "MID"
        app.on_event(key(KeyCode::Delete)); // removes 'I' -> "MD"
        app.on_event(ctrl('e'));
        app.on_event(ctrl('w')); // removes "abcd"
        match &app.modal {
            Some(Modal::Recovery(form)) => assert_eq!(form.key.as_str(), "EsTj MD "),
            other => panic!("unexpected modal: {other:?}"),
        }
        app.on_event(key(KeyCode::Enter));
        let _ = drain(&mut commands);
        match &mut app.modal {
            Some(Modal::Recovery(form)) => {
                assert_eq!(form.key, "");
                form.busy = false;
            }
            other => panic!("unexpected modal: {other:?}"),
        }
        type_text(&mut app, "retrykey");
        match &app.modal {
            Some(Modal::Recovery(form)) => {
                assert_eq!(form.key, "retrykey");
                assert!(!format!("{form:?}").contains("retrykey"));
            }
            other => panic!("unexpected modal: {other:?}"),
        }
        app.on_event(key(KeyCode::Esc));

        // 2. SettingsMenu::DownloadDir: mid-text editing & click-to-place.
        app.perform(Action::OpenSettings);
        let row_idx = match &app.modal {
            Some(Modal::Settings(m)) => crate::modal::Setting::ALL
                .iter()
                .filter(|s| m.shows(**s))
                .position(|s| *s == crate::modal::Setting::DownloadDir)
                .unwrap(),
            other => panic!("unexpected modal: {other:?}"),
        };
        for _ in 0..row_idx {
            app.on_event(key(KeyCode::Down));
        }
        app.on_event(key(KeyCode::Enter));
        app.on_event(ctrl('u'));
        type_text(&mut app, "/tmp/inbox old");
        app.on_event(ctrl('w')); // -> "/tmp/inbox "
        app.on_event(alt('b'));
        app.on_event(key(KeyCode::Char('2'))); // "/tmp/2inbox "
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "/tmp/2inbox");
        app.on_event(click(col + 6, row)); // right after '2'
        app.on_event(ctrl('k')); // -> "/tmp/2"
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.download_dir, "/tmp/2");
        app.on_event(key(KeyCode::Esc));

        // 3. EmojiPicker: plain Left/Right step grid; word motion & shortcuts edit query; click places.
        app.on_event(alt('e'));
        type_text(&mut app, "thumbsup extra");
        app.on_event(ctrl('k')); // no-op at end
        app.on_event(ctrl_key(KeyCode::Left)); // before "extra"
        app.on_event(ctrl('k')); // deletes "extra" -> "thumbsup "
        app.on_event(key(KeyCode::Backspace)); // "thumbsup"
        let before_sel = match &app.modal {
            Some(Modal::Emoji(p)) => {
                assert_eq!(p.query, "thumbsup");
                p.selected
            }
            other => panic!("unexpected modal: {other:?}"),
        };
        // Wait: "thumbsup" might only have 1-2 results, use empty or broader query to verify Right steps grid.
        app.on_event(ctrl('u'));
        type_text(&mut app, "smile cat");
        redraw(&mut app, &mut terminal);
        let sel0 = match &app.modal {
            Some(Modal::Emoji(p)) => p.selected,
            _ => unreachable!(),
        };
        app.on_event(ctrl('u'));
        type_text(&mut app, "heart");
        redraw(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Right));
        let sel1 = match &app.modal {
            Some(Modal::Emoji(p)) => p.selected,
            _ => unreachable!(),
        };
        assert_eq!(sel1, sel0 + 1);
        app.on_event(key(KeyCode::Left));
        // Now use Alt-B / Delete / click-to-place on "heart".
        let (col, row) = find(&terminal, "heart");
        app.on_event(click(col + 2, row)); // he|art
        app.on_event(key(KeyCode::Delete)); // he|rt
        match &app.modal {
            Some(Modal::Emoji(p)) => assert_eq!(p.query, "hert"),
            other => panic!("unexpected modal: {other:?}"),
        }
        let _ = before_sel;
    }

    #[test]
    fn sidebar_filter_edits_mid_text_handles_graphemes_and_clicks_to_place() {
        let (mut app, mut terminal, _commands) = connected();
        let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
        let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

        app.set_focus(Pane::Sidebar);
        type_text(&mut app, "cafe");
        app.on_event(key(KeyCode::Char('\u{0301}'))); // combining acute -> "cafe\u{0301}"
        type_text(&mut app, " 👍🏽 alp");
        app.on_event(ctrl_key(KeyCode::Left));
        app.on_event(ctrl('a'));
        app.on_event(key(KeyCode::Delete)); // drops 'c'
        app.on_event(key(KeyCode::Char('C')));
        app.on_event(ctrl('e'));
        app.on_event(ctrl('w')); // drops "alp"
        assert_eq!(app.sidebar.filter, "Cafe\u{0301} 👍🏽 ");
        // One Backspace after space removes ' ', next single Backspace removes whole 👍🏽.
        app.on_event(key(KeyCode::Backspace));
        app.on_event(key(KeyCode::Backspace));
        assert_eq!(app.sidebar.filter, "Cafe\u{0301} ");

        // Redraw and click at column 2 of the filter text (between 'a' and 'f').
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, " / Cafe\u{0301}");
        app.on_event(click(col + 3 + 2, row));
        app.on_event(key(KeyCode::Char('X')));
        assert_eq!(app.sidebar.filter, "CaXfe\u{0301} ");
    }

    /// Connected to a fake worker: `!a` Alpha (open, with two messages), `!b` Beta
    /// and an invitation.
    fn with_worker() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
        let (handle, mut commands) = MatrixHandle::for_test();
        let config = crate::config::Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        app.on_matrix(MatrixEvent::CaughtUp);
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
            summary("!i", "Invited", RoomCategory::Invite, 0),
        ]));
        let message = |n: usize| Message {
            id: n.to_string(),
            item: Some(ItemRef::Event(format!("$e{n}"))),
            sender: "ann".into(),
            body: format!("line {n}"),
            ..Message::default()
        };
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages: vec![message(0), message(1)],
            reached_start: true,
            detached: None,
        });
        while commands.try_recv().is_ok() {}
        (app, commands)
    }

    fn commands_sent(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
    ) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            seen.push(command.describe());
        }
        seen
    }

    fn clicked(room_id: &str) -> MatrixEvent {
        MatrixEvent::NoticeClicked {
            room_id: room_id.into(),
            event: None,
        }
    }

    /// The window is raised by the event loop, asked by the app: in tests, which
    /// may run inside a desktop that would obey, nothing is asked at all.
    #[test]
    fn a_clicked_notification_asks_for_the_window_to_come_to_the_front() {
        let (mut app, _commands) = with_worker();
        app.on_matrix(clicked("!b"));
        assert_eq!(app.take_os_requests(), []);
        app.notification_click_command = Some("raise-me".to_owned());
        app.on_matrix(clicked("!a"));
        let asked = app.take_os_requests();
        assert_eq!(asked, [OsRequest::RaiseWindow("raise-me".to_owned())]);
        // Nothing of the command in debug output.
        assert_eq!(format!("{asked:?}"), "[RaiseWindow]");
        // A room that is gone raises nothing.
        app.on_matrix(clicked("!gone"));
        assert_eq!(app.take_os_requests(), []);
    }

    #[test]
    fn a_clicked_notification_opens_its_room_like_the_room_list_does() {
        let (mut app, mut commands) = with_worker();
        assert_eq!(clicked("!b").describe(), "NoticeClicked(!b)");
        // Something half written, and a message selected, in the open room.
        type_text(&mut app, "half a thought");
        app.on_matrix(clicked("!b"));
        assert_eq!(app.active, 1);
        assert_eq!(app.focus, Pane::Composer);
        // The draft stays with its room, in the store as well.
        assert_eq!(app.composer.text(), "");
        assert_eq!(app.rooms[0].draft, "half a thought");
        assert_eq!(
            commands_sent(&mut commands),
            [
                "Typing(!a, true)",
                "Typing(!a, false)",
                "SaveDraft(!a, 14 bytes)",
                "FetchMembers(!b)",
                "OpenRoom(!b)"
            ]
        );

        // What was only being looked at makes way: the palette, a menu, the help.
        app.perform(Action::OpenPalette);
        assert!(app.modal.is_some());
        app.on_matrix(clicked("!a"));
        assert!(app.modal.is_none());
        assert_eq!(app.active, 0);
        assert_eq!(app.composer.text(), "half a thought");
        commands_sent(&mut commands);
        app.perform(Action::ToggleHelp);
        app.on_matrix(clicked("!b"));
        assert!(!app.help_open);
        assert_eq!(app.active, 1);
        // A search across rooms is ended properly.
        app.perform(Action::SearchEverywhere);
        commands_sent(&mut commands);
        app.on_matrix(clicked("!a"));
        assert!(app.modal.is_none());
        assert!(commands_sent(&mut commands).contains(&"CancelSearch".to_owned()));

        // A room that a space hides is shown in the list as well.
        app.on_matrix(MatrixEvent::Spaces(vec![crate::matrix::SpaceSummary {
            id: "!s".into(),
            name: "Space".into(),
            level: 0,
            rooms: vec!["!a".into()],
            ..Default::default()
        }]));
        app.select_space(Some(0));
        assert!(app.space.is_some());
        app.on_matrix(clicked("!b"));
        assert_eq!(app.active, 1);
        assert!(app.space.is_none());
        assert_eq!(app.cursor_room(), Some(1));
    }

    #[test]
    fn a_click_for_the_open_room_or_a_room_that_is_gone_changes_nothing() {
        let (mut app, mut commands) = with_worker();
        // The open room: the place in the messages, a selection and a thread stay.
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.scroll = 3;
        let selected = app.timeline.selected;
        assert!(selected.is_some());
        let generation = app.generation;
        app.on_matrix(clicked("!a"));
        assert_eq!(
            (app.active, app.focus, app.timeline.scroll),
            (0, Pane::Timeline, 3)
        );
        assert_eq!(app.timeline.selected, selected);
        assert_eq!(app.generation, generation);
        app.perform(Action::OpenThread);
        assert!(app.thread_open());
        commands_sent(&mut commands);
        app.on_matrix(clicked("!a"));
        assert!(app.thread_open());
        assert_eq!(commands_sent(&mut commands), Vec::<String>::new());

        // A room that has left the list since (or never was in it): nothing, and a
        // popup that is open stays.
        app.perform(Action::OpenPalette);
        app.on_matrix(clicked("!gone"));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert_eq!(app.active, 0);
        assert!(app.thread_open());
        assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
    }

    #[test]
    fn a_click_ends_a_jump_that_is_under_way_and_a_view_of_older_messages() {
        let slice = |generation: u64, room: &str| MatrixEvent::Timeline {
            room_id: room.into(),
            generation,
            messages: vec![Message {
                id: "old".into(),
                item: Some(ItemRef::Event("$old".into())),
                sender: "ann".into(),
                body: "long ago".into(),
                ..Message::default()
            }],
            reached_start: false,
            detached: Some(crate::matrix::DetachedTimeline {
                target_event: "$old".into(),
                thread_root: None,
                reached_end: false,
            }),
        };
        // The generation of the jump that was asked for last.
        let asked = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            let mut found = None;
            while let Ok(command) = commands.try_recv() {
                if let MatrixCmd::OpenEvent { generation, .. } = command {
                    found = Some(generation);
                }
            }
            found.expect("no jump was asked for")
        };

        // A jump into the other room is on its way; the notification of the open
        // room is clicked. The jump is called off, and its late answer changes
        // nothing.
        let (mut app, mut commands) = with_worker();
        app.jump_to_event("!b".into(), "$old".into(), None);
        let jump = asked(&mut commands);
        app.on_matrix(clicked("!a"));
        assert_eq!(
            commands_sent(&mut commands),
            [format!("CancelOpenEvent(generation {jump})")]
        );
        app.on_matrix(slice(jump, "!b"));
        assert_eq!(app.active, 0);
        assert!(!app.timeline.detached);

        // The same with a click for another room: that room is opened, as from the
        // room list, and shows its newest messages.
        app.jump_to_event("!b".into(), "$old".into(), None);
        let jump = asked(&mut commands);
        app.on_matrix(clicked("!b"));
        assert_eq!(
            commands_sent(&mut commands),
            [
                format!("CancelOpenEvent(generation {jump})"),
                "FetchMembers(!b)".to_owned(),
                "OpenRoom(!b)".to_owned()
            ]
        );
        app.on_matrix(slice(jump, "!b"));
        assert!(!app.timeline.detached);
        assert!(app.messages().is_empty());

        // The view shows an older part of a room (a jump arrived). A click for
        // another room opens that one as usual.
        app.jump_to_event("!a".into(), "$old".into(), None);
        let jump = asked(&mut commands);
        app.on_matrix(slice(jump, "!a"));
        assert!(app.timeline.detached);
        assert_eq!(app.active, 0);
        commands_sent(&mut commands);
        app.on_matrix(clicked("!b"));
        assert_eq!(app.active, 1);
        assert!(!app.timeline.detached);
        assert_eq!(
            commands_sent(&mut commands),
            ["FetchMembers(!b)", "OpenRoom(!b)"]
        );
        // A click for the room itself goes back to its newest messages.
        app.jump_to_event("!b".into(), "$old".into(), None);
        let jump = asked(&mut commands);
        app.on_matrix(slice(jump, "!b"));
        assert!(app.timeline.detached);
        commands_sent(&mut commands);
        app.on_matrix(clicked("!b"));
        assert!(!app.timeline.detached);
        assert_eq!(commands_sent(&mut commands), ["OpenRoom(!b)"]);
    }

    #[test]
    fn a_click_is_ignored_while_a_question_has_to_be_answered() {
        // The recovery key is asked for.
        let (mut app, mut commands) = with_worker();
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        app.on_matrix(clicked("!b"));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        assert_eq!(app.active, 0);
        // A device verification is under way.
        app.modal = Some(Modal::Verify(crate::verify::VerifyPopup::flow()));
        app.on_matrix(clicked("!b"));
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        assert_eq!(app.active, 0);
        assert_eq!(commands_sent(&mut commands), Vec::<String>::new());

        // The session ended and the login form is up; the rooms of the old session
        // are not gone into, and neither are those of the next one before it is in.
        let (mut app, mut commands) = with_worker();
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        app.on_matrix(clicked("!b"));
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        app.modal = None;
        app.on_matrix(clicked("!b"));
        assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
    }

    fn screen_text(terminal: &Terminal<TestBackend>) -> String {
        format!("{}", terminal.backend())
    }

    fn toast_text(app: &App) -> Option<&str> {
        app.toast.as_ref().map(|(text, _)| text.as_str())
    }

    fn detached_timeline(
        room_id: &str,
        generation: u64,
        target_event: &str,
        thread_root: Option<&str>,
        reached_end: bool,
        messages: Vec<Message>,
    ) -> MatrixEvent {
        MatrixEvent::Timeline {
            room_id: room_id.to_owned(),
            generation,
            messages,
            reached_start: false,
            detached: Some(crate::matrix::DetachedTimeline {
                target_event: target_event.to_owned(),
                thread_root: thread_root.map(str::to_owned),
                reached_end,
            }),
        }
    }

    #[test]
    fn unloaded_detached_jump_banner_and_return_to_live_paths() {
        let (mut app, mut terminal, mut commands) = connected();
        app.rooms[0].messages = (40..50)
            .map(|i| remote(&i.to_string(), "ann", &format!("live {i}")))
            .collect();
        drain(&mut commands);

        // Jump to an unloaded message in the active room.
        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        assert_eq!(
            drain(&mut commands),
            [format!("OpenEvent(!a, generation {generation})")]
        );

        let slice = (0..10)
            .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));
        assert!(app.timeline.detached);
        assert!(!app.timeline.reached_end);
        assert_eq!(app.timeline.selected, Some(5));
        assert_eq!(app.focus, Pane::Timeline);
        redraw(&mut app, &mut terminal);
        let text = screen_text(&terminal);
        assert!(text.contains("viewing older messages"), "{text}");

        // End (JumpToNewest) clears detached mode and asks for the live timeline.
        app.on_event(key(KeyCode::End));
        assert!(!app.timeline.detached);
        let cmds = drain(&mut commands);
        assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
        app.on_matrix(timeline(&app, vec![remote("50", "ann", "live 50")]));
        assert!(!app.timeline.detached);
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("viewing older messages"));

        // Clicking the detached banner returns to live too.
        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice = (0..10)
            .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "viewing older messages");
        app.on_event(click(col + 1, row));
        assert!(!app.timeline.detached);
        let cmds = drain(&mut commands);
        assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");

        // Sending a text message while detached returns to the live timeline.
        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice = (0..10)
            .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));
        app.set_focus(Pane::Composer);
        type_text(&mut app, "back to present");
        app.on_event(key(KeyCode::Enter));
        assert!(!app.timeline.detached);
        let cmds = drain(&mut commands);
        assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
        assert!(cmds.iter().any(|c| c == "Send(!a)"), "{cmds:?}");

        // Sending attachments while detached returns to live too.
        let note =
            std::env::temp_dir().join(format!("matrix-rat-jump-note-{}.txt", std::process::id()));
        std::fs::write(&note, b"hello attachment").unwrap();
        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice = (0..10)
            .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));
        app.attach.pending.insert(
            ("!a".to_owned(), None),
            vec![crate::upload::Chosen {
                source: note.clone().into(),
                name: "note.txt".to_owned(),
                size: 16,
            }],
        );
        redraw(&mut app, &mut terminal);
        app.set_focus(Pane::Composer);
        app.on_event(key(KeyCode::Enter));
        let _ = std::fs::remove_file(&note);
        assert!(!app.timeline.detached);
        let cmds = drain(&mut commands);
        assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
        assert!(
            cmds.iter().any(|c| c == "SendFiles(!a, 1 files)"),
            "{cmds:?}"
        );

        // Returning to live inside a detached thread sends OpenThread instead of OpenRoom.
        app.jump_to_event("!a".into(), "$ev2".into(), Some("$root".into()));
        let generation = app.next_gen;
        drain(&mut commands);
        let thread_slice = vec![
            remote("1", "bob", "older reply 1"),
            remote("2", "bob", "older reply 2"),
        ];
        app.on_matrix(detached_timeline(
            "!a",
            generation,
            "$ev2",
            Some("$root"),
            false,
            thread_slice,
        ));
        assert!(app.thread_open());
        assert!(app.timeline.detached);
        app.after_a_pause();
        app.on_event(key(KeyCode::End));
        assert!(app.thread_open());
        assert!(!app.timeline.detached);
        let cmds = drain(&mut commands);
        assert!(
            cmds.iter().any(|c| c == "OpenThread(!a, $root)"),
            "{cmds:?}"
        );
    }

    #[test]
    fn return_to_live_and_timeline_reset_remap_compose_and_selection_by_event_id() {
        let with_id = |id: &str, event: &str, sender: &str, body: &str| Message {
            id: id.into(),
            item: Some(ItemRef::Event(event.into())),
            sender: sender.into(),
            own: sender == "me",
            time: "10:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        };

        // 1. Reply and selection started in a detached slice (prefix `t2-`) survive
        //    "back to live" when the live timeline (`t1-`) carries the same event id.
        let (mut app, _terminal, mut commands) = connected();
        app.rooms[0].messages = vec![with_id("t1-0", "$ev_live", "ann", "live")];
        drain(&mut commands);

        app.jump_to_event("!a".into(), "$ev_target".into(), None);
        let jump_gen = app.next_gen;
        drain(&mut commands);
        app.on_matrix(detached_timeline(
            "!a",
            jump_gen,
            "$ev_target",
            None,
            false,
            vec![
                with_id("t2-0", "$ev_earlier", "bob", "earlier"),
                with_id("t2-1", "$ev_target", "bob", "target"),
            ],
        ));
        assert!(app.timeline.detached);
        assert_eq!(app.timeline.selected, Some(1));
        app.compose_mode = ComposeMode::Reply(1);

        // Return to live; the live list has different timeline ids (`t1-*`) and `$ev_target`
        // now sits at index 0.
        app.return_to_live();
        drain(&mut commands);
        app.on_matrix(timeline(
            &app,
            vec![
                with_id("t1-0", "$ev_target", "bob", "target"),
                with_id("t1-1", "$ev_newest", "ann", "newest"),
            ],
        ));
        assert_eq!(app.compose_mode, ComposeMode::Reply(0));
        assert_eq!(app.timeline.selected, Some(0));

        // 2. Edit started in a detached slice cancels cleanly when the event is absent
        //    from the live timeline, even if local ids happen to collide.
        app.jump_to_event("!a".into(), "$ev_old_mine".into(), None);
        let jump_gen = app.next_gen;
        drain(&mut commands);
        app.on_matrix(detached_timeline(
            "!a",
            jump_gen,
            "$ev_old_mine",
            None,
            false,
            vec![with_id("0", "$ev_old_mine", "me", "old mine")],
        ));
        app.composer.set_text("unsent draft");
        app.begin_edit(0, "old mine");
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));

        app.return_to_live();
        drain(&mut commands);
        app.toast = None;
        app.on_matrix(timeline(
            &app,
            vec![with_id("0", "$ev_other_mine", "me", "other mine")],
        ));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), "unsent draft");
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("Edit cancelled")),
            "expected cancel toast, got {:?}",
            app.toast.as_ref().map(|(m, _)| m)
        );

        // 3. A timeline rebuilt after `TimelineReset` (new prefix `t3-`) also keeps reply
        //    and selection on the same event id (with a newer message after it so index 1
        //    cannot pass via the last-message fallback).
        app.compose_mode = ComposeMode::Reply(0);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation,
        });
        app.on_matrix(timeline(
            &app,
            vec![
                with_id("t3-0", "$ev_before", "ann", "before"),
                with_id("t3-1", "$ev_other_mine", "me", "other mine"),
                with_id("t3-2", "$ev_after", "bob", "after"),
            ],
        ));
        assert_eq!(app.compose_mode, ComposeMode::Reply(1));
        assert_eq!(app.timeline.selected, Some(1));
    }

    #[test]
    fn timeline_reset_keeps_transaction_target_and_toasts_on_cancel() {
        let remote_msg = |id: &str, event: &str, body: &str| Message {
            id: id.into(),
            item: Some(ItemRef::Event(event.into())),
            sender: "ann".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        };
        let sending_msg = |id: &str, txn: &str, body: &str| Message {
            id: id.into(),
            item: Some(ItemRef::Transaction(txn.into())),
            sender: "me".into(),
            own: true,
            state: SendState::Sending,
            time: "10:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        };

        let (mut app, _terminal, mut commands) = connected();
        app.rooms[0].messages = vec![
            sending_msg("t1-0", "txn-sending", "still sending"),
            remote_msg("t1-1", "$ev_after", "after"),
        ];
        app.timeline.generation = Some(app.generation);
        app.composer.set_text("saved draft");
        app.begin_edit(0, "still sending");
        type_text(&mut app, " revised");
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        assert_eq!(app.compose_mode, ComposeMode::Edit(0));
        drain(&mut commands);

        // TimelineReset + rebuilt timeline (`t2-*`): edit, edited text, and selection all
        // stay on `txn-sending` at index 1 (not last index 2).
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation,
        });
        app.on_matrix(timeline(
            &app,
            vec![
                remote_msg("t2-0", "$ev_before", "before"),
                sending_msg("t2-1", "txn-sending", "still sending"),
                remote_msg("t2-2", "$ev_after", "after"),
            ],
        ));
        assert_eq!(app.compose_mode, ComposeMode::Edit(1));
        assert_eq!(app.composer.text(), "still sending revised");
        assert_eq!(app.timeline.selected, Some(1));

        // Reply on the same `Transaction` target also survives a reset.
        app.cancel_compose();
        app.compose_mode = ComposeMode::Reply(1);
        app.timeline.selected = Some(1);
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation,
        });
        app.on_matrix(timeline(
            &app,
            vec![
                sending_msg("t3-0", "txn-sending", "still sending"),
                remote_msg("t3-1", "$ev_after", "after"),
            ],
        ));
        assert_eq!(app.compose_mode, ComposeMode::Reply(0));
        assert_eq!(app.timeline.selected, Some(0));

        // When the reply target vanishes across a reset, cancelling shows a toast.
        app.toast = None;
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation: app.generation,
        });
        app.on_matrix(timeline(
            &app,
            vec![remote_msg("t4-0", "$ev_after", "after")],
        ));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("Reply cancelled")),
            "expected reply-cancel toast, got {:?}",
            app.toast.as_ref().map(|(m, _)| m)
        );
    }

    #[test]
    fn jump_failure_toasts_without_touching_active_view() {
        let (mut app, _terminal, mut commands) = connected();
        app.rooms[0].messages = vec![remote("1", "ann", "first"), remote("2", "bob", "second")];
        app.timeline.selected = Some(1);
        app.timeline.scroll = 4;
        app.composer.set_text("draft in progress");
        let saved_gen = app.generation;
        drain(&mut commands);

        app.jump_to_event("!b".into(), "$missing".into(), None);
        let jump_gen = app.next_gen;
        assert_eq!(
            drain(&mut commands),
            [format!("OpenEvent(!b, generation {jump_gen})")]
        );

        // Stale JumpFailed for another generation is ignored.
        app.on_matrix(MatrixEvent::JumpFailed {
            generation: jump_gen.saturating_sub(1),
            reason: "stale failure".into(),
        });
        assert!(app.toast.is_none());
        assert!(app.pending_jump.is_some());

        app.on_matrix(MatrixEvent::JumpFailed {
            generation: jump_gen,
            reason: "Message not found".into(),
        });
        assert!(app.pending_jump.is_none());
        assert_eq!(toast_text(&app), Some("Message not found"));
        assert_eq!(app.active, 0);
        assert_eq!(app.generation, saved_gen);
        assert_eq!(app.rooms[0].messages.len(), 2);
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(app.timeline.scroll, 4);
        assert_eq!(app.composer.text(), "draft in progress");
    }

    #[test]
    fn detached_view_blocks_read_receipts_and_keeps_live_unreads_intact() {
        let (mut app, mut terminal, mut commands) = connected();
        app.rooms[0].messages = vec![remote("10", "ann", "recent")];
        redraw(&mut app, &mut terminal);
        drain(&mut commands);

        app.jump_to_event("!a".into(), "$ev2".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice = (0..5)
            .map(|i| remote(&i.to_string(), "bob", &format!("slice {i}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev2", None, false, slice,
        ));
        redraw(&mut app, &mut terminal);
        app.after_draw();

        // Reading a historical slice never marks the live room read.
        let cmds = drain(&mut commands);
        assert!(!cmds.iter().any(|c| c.contains("MarkRead")), "{cmds:?}");
        assert!(app.timeline.marked_read.is_none());

        // Sidebar unread counters continue updating while detached.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 3),
            summary("!b", "Beta", RoomCategory::Room, 2),
        ]));
        assert_eq!(app.rooms[0].unread, 3);
        assert_eq!(app.rooms[1].unread, 2);

        // Returning to live and redrawing resumes read receipts cleanly.
        app.on_event(key(KeyCode::End));
        drain(&mut commands);
        app.on_matrix(timeline(&app, vec![remote("11", "ann", "newest")]));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        let cmds = drain(&mut commands);
        assert!(cmds.iter().any(|c| c == "MarkRead(!a)"), "{cmds:?}");
    }

    #[test]
    fn detached_forward_pagination_anchors_view_and_stops_at_end() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);

        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice: Vec<Message> = (0..25)
            .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));

        // Scroll down to the bottom of the slice (`scroll == 0`), triggering forward pagination.
        for _ in 0..8 {
            app.on_event(key(KeyCode::PageDown));
        }
        assert_eq!(app.timeline.scroll, 0);
        frame(&mut app, &mut terminal);
        assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);
        assert!(app.timeline.loading_newer);
        redraw(&mut app, &mut terminal);
        assert!(screen_text(&terminal).contains("loading newer messages"));

        // Deliver newer messages; viewport anchor keeps bottom visible line above the new messages.
        let mut expanded: Vec<Message> = (0..32)
            .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
            .collect();
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages: expanded.clone(),
            reached_start: false,
            detached: Some(crate::matrix::DetachedTimeline {
                target_event: "$ev5".into(),
                thread_root: None,
                reached_end: false,
            }),
        });
        app.on_matrix(MatrixEvent::PaginatedForwards {
            generation: app.generation,
            reached_end: false,
        });
        assert!(!app.timeline.loading_newer);
        redraw(&mut app, &mut terminal);
        let text = screen_text(&terminal);
        assert!(
            app.timeline.scroll > 0,
            "anchor should hold above newer items"
        );
        assert!(text.contains("msg 24"), "{text}");

        // Scroll down again to reach the bottom, then hit the end of the timeline.
        for _ in 0..8 {
            app.on_event(key(KeyCode::PageDown));
        }
        assert_eq!(app.timeline.scroll, 0);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);

        expanded.push(remote("32", "bob", "msg 32"));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages: expanded,
            reached_start: false,
            detached: Some(crate::matrix::DetachedTimeline {
                target_event: "$ev5".into(),
                thread_root: None,
                reached_end: true,
            }),
        });
        app.on_matrix(MatrixEvent::PaginatedForwards {
            generation: app.generation,
            reached_end: true,
        });
        assert!(app.timeline.reached_end);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert!(
            !drain(&mut commands)
                .iter()
                .any(|c| c.contains("PaginateForwards"))
        );
    }

    /// A page of newer messages of a detached slice that could not be loaded is not its
    /// end: the pill goes, and scrolling down asks again.
    #[test]
    fn a_failed_page_of_newer_messages_is_not_the_end_of_the_slice() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice: Vec<Message> = (0..25)
            .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));
        for _ in 0..8 {
            app.on_event(key(KeyCode::PageDown));
        }
        frame(&mut app, &mut terminal);
        assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);

        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: true,
        });
        assert!(!app.timeline.loading_newer && !app.timeline.reached_end);
        redraw(&mut app, &mut terminal);
        assert!(!screen_text(&terminal).contains("loading newer messages"));
        app.on_event(key(KeyCode::PageDown));
        redraw(&mut app, &mut terminal);
        app.after_draw();
        assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);
    }

    /// A short slice whose newer page fails asks once, not again and again by itself:
    /// filling it starts again when the sync is back, or after a restart.
    #[test]
    fn a_short_slice_whose_newer_page_fails_asks_once_until_the_sync_is_back() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.jump_to_event("!a".into(), "$ev5".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        let slice: Vec<Message> = (0..3)
            .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
            .collect();
        app.on_matrix(detached_timeline(
            "!a", generation, "$ev5", None, false, slice,
        ));
        let forwards = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            drain(commands)
                .iter()
                .filter(|c| c.starts_with("PaginateForwards"))
                .count()
        };
        let mut asked = 0;
        for _ in 0..6 {
            frame(&mut app, &mut terminal);
            asked += forwards(&mut commands);
            app.on_matrix(MatrixEvent::PaginateFailed {
                generation: app.generation,
                newer: true,
            });
        }
        frame(&mut app, &mut terminal);
        asked += forwards(&mut commands);
        assert!(!app.timeline.view_full, "the slice is short");
        assert_eq!(asked, 1, "one request, not one after each failure");

        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        frame(&mut app, &mut terminal);
        assert_eq!(
            forwards(&mut commands),
            1,
            "asked again when the sync is back"
        );

        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: true,
        });
        app.clear_in_flight_for_restart();
        assert_eq!(
            app.timeline.empty_forward_batches, 0,
            "a restart starts afresh"
        );
        // The refusal of a request that went out before the restart comes late: it
        // stops nothing (no request is in flight).
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: true,
        });
        assert_eq!(app.timeline.empty_forward_batches, 0, "a late refusal");
    }

    #[test]
    fn opening_links_handles_event_room_user_broken_and_http() {
        let (mut app, _terminal, mut commands) = connected();
        app.rooms[0].alias = Some("#alpha:example.org".into());
        app.rooms[0].messages = vec![remote("1", "ann", "already here")];
        app.rooms[1].id = "!b:example.org".into();
        drain(&mut commands);

        // 1. Joined event by room ID -> OpenEvent.
        assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org/%24old"));
        let jump1_gen = app.next_gen;
        assert_eq!(
            drain(&mut commands),
            [format!("OpenEvent(!b:example.org, generation {jump1_gen})")]
        );
        assert!(app.take_opened().is_empty());

        // 2. Joined event by room alias ($ev1 loaded in room 0 -> selects locally and cancels prior jump).
        assert!(app.try_open_matrix_link("matrix:r/alpha:example.org/e/ev1"));
        assert_eq!(
            drain(&mut commands),
            [format!("CancelOpenEvent(generation {jump1_gen})")]
        );
        assert_eq!(app.timeline.selected, Some(0));

        // 3. Event in an unjoined room -> toast, never OpenEvent or browser.
        assert!(app.try_open_matrix_link("https://matrix.to/#/%21unknown:example.org/%24ev"));
        assert_eq!(
            toast_text(&app),
            Some("Join this room before jumping to a message in it")
        );
        assert!(drain(&mut commands).is_empty());
        assert!(app.take_opened().is_empty());

        // 4. Joined room link -> switches room.
        assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org"));
        assert_eq!(app.active, 1);
        drain(&mut commands);

        // 5. Unjoined room with ?via= -> Stage::Preview (never joins sight unseen).
        assert!(app.try_open_matrix_link(
            "https://matrix.to/#/%23public:example.org?via=one.org&via=two.org"
        ));
        match &app.modal {
            Some(Modal::New(popup)) => {
                assert_eq!(popup.stage, crate::manage::Stage::Preview);
                assert_eq!(popup.preview_target, "#public:example.org");
                assert_eq!(
                    popup.preview_via,
                    vec!["one.org".to_owned(), "two.org".to_owned()]
                );
                assert!(popup.preview_loading);
            }
            other => panic!("expected Preview modal, got {other:?}"),
        }
        assert_eq!(
            drain(&mut commands),
            vec!["Manage(Preview(request 1, via 2 servers))".to_owned()]
        );
        app.modal = None;

        // 6. User link -> UserInfo modal for that user.
        assert!(app.try_open_matrix_link("matrix:u/carol:example.org"));
        match &app.modal {
            Some(Modal::UserInfo(popup)) => {
                assert_eq!(popup.user_id, "@carol:example.org");
            }
            other => panic!("expected UserInfo modal, got {other:?}"),
        }
        app.modal = None;

        // 7. Broken Matrix link -> toast, never launches browser.
        assert!(app.try_open_matrix_link("https://matrix.to/#/not-valid"));
        assert!(app.toast.is_some());
        assert!(app.take_opened().is_empty());

        // 8. Normal HTTP link inside a selected message -> opens external browser.
        let web = remote("2", "ann", "see https://example.com/docs");
        app.rooms[app.active].messages.push(web);
        app.timeline.selected = Some(app.rooms[app.active].messages.len() - 1);
        app.set_focus(Pane::Timeline);
        app.perform(Action::Open);
        assert_eq!(app.take_opened(), ["https://example.com/docs"]);
    }

    #[test]
    fn jump_to_reply_supports_loaded_unloaded_quote_click_menu_and_non_replies() {
        let (mut app, mut terminal, mut commands) = connected();
        let m0 = remote("0", "ann", "root question");
        let mut m1 = remote("1", "bob", "loaded reply");
        m1.reply_to = Some(("ann".into(), "root question".into()));
        m1.reply_event = Some("$ev0".into());
        let mut m2 = remote("2", "bob", "unloaded reply");
        m2.reply_to = Some(("ann".into(), "an earlier message".into()));
        m2.reply_event = Some("$ev_old".into());
        app.rooms[0].messages = vec![m0, m1, m2];
        drain(&mut commands);

        // Loaded reply via `p` key selects target locally.
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.on_event(key(KeyCode::Char('p')));
        assert_eq!(app.timeline.selected, Some(0));
        assert!(drain(&mut commands).is_empty());

        // Clicking the quote line jumps to m0 too.
        app.timeline.selected = Some(1);
        redraw(&mut app, &mut terminal);
        let (col, quote_row) = find(&terminal, "┃ ann: root question");
        app.on_event(click(col, quote_row));
        assert_eq!(app.timeline.selected, Some(0));

        // Message context menu offers "Go to replied message" for replies.
        app.timeline.selected = Some(1);
        app.perform(Action::ContextMenu);
        match &app.modal {
            Some(Modal::Menu(menu)) => {
                assert!(
                    menu.items
                        .iter()
                        .any(|item| item.label == "Go to replied message"),
                    "{:?}",
                    menu.items
                        .iter()
                        .map(|item| &item.label)
                        .collect::<Vec<_>>()
                );
            }
            other => panic!("expected message menu, got {other:?}"),
        }
        app.modal = None;

        // Unloaded reply via `p` dispatches OpenEvent.
        app.timeline.selected = Some(2);
        app.on_event(key(KeyCode::Char('p')));
        assert_eq!(
            drain(&mut commands),
            [format!("OpenEvent(!a, generation {})", app.next_gen)]
        );

        // Non-reply message via `p` shows a clear toast.
        app.cancel_pending_jump();
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Char('p')));
        assert_eq!(toast_text(&app), Some("That message is not a reply"));
    }

    #[test]
    fn a_start_link_to_a_room_that_arrives_late_opens_the_room_not_a_preview() {
        let (mut app, _terminal) = drawn();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        app.user_id = Some("@me:example.org".into());
        app.startup_room_wait = Duration::from_secs(3600);
        app.startup_target = Some("!late:example.org".into());

        // Synced, with a first list that does not have the room yet: nothing is decided.
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            "!a:example.org",
            "Alpha",
            RoomCategory::Room,
            0,
        )]));
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        app.on_tick();
        assert!(app.startup_target.is_some());
        assert!(app.modal.is_none());

        // The room arrives: it is opened.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!late:example.org", "Late", RoomCategory::Room, 0),
        ]));
        assert!(app.startup_target.is_none());
        assert!(app.modal.is_none());
        assert_eq!(app.room_id().as_deref(), Some("!late:example.org"));
        drain(&mut commands);

        // A popup in the way stops the wait; it starts again afterwards.
        app.startup_target = Some("!behind:example.org".into());
        app.startup_missing_since = None;
        app.on_tick();
        assert!(app.startup_missing_since.is_some());
        app.perform(Action::OpenEmoji);
        assert!(app.modal.is_some());
        app.on_tick();
        assert!(app.startup_missing_since.is_none());
        app.modal = None;
        app.startup_target = None;

        // A room that never arrives is previewed once the wait is over.
        app.startup_target = Some("!never:example.org".into());
        app.startup_missing_since = None;
        app.on_tick();
        assert!(app.startup_target.is_some());
        app.startup_room_wait = Duration::ZERO;
        app.on_tick();
        assert!(app.startup_target.is_none());
        assert!(app.modal.is_some());
    }

    #[test]
    fn cli_startup_target_waits_for_sync_and_recovery_and_fires_once() {
        let (mut app, _terminal) = drawn();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        app.startup_target = Some("https://matrix.to/#/%21b:example.org/%24start".into());

        // NeedLogin must not drop startup_target.
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(app.startup_target.is_some());
        assert!(drain(&mut commands).is_empty());

        // LoggedIn + Recovery(NeedsKey) opens recovery and keeps target deferred.
        app.modal = None;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Recovery(
            crate::matrix::RecoveryStatus::NeedsKey,
        ));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        let pre_cmds = drain(&mut commands);
        assert!(
            !pre_cmds.iter().any(|c| c.starts_with("OpenEvent")),
            "{pre_cmds:?}"
        );

        // Unlocking recovery executes startup_target once and clears it.
        app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
        assert!(app.modal.is_none());
        assert!(app.startup_target.is_none());
        let cmds = drain(&mut commands);
        assert_eq!(
            cmds,
            [format!(
                "OpenEvent(!b:example.org, generation {})",
                app.next_gen
            )]
        );

        // Further room updates never re-trigger the consumed startup_target.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        assert!(drain(&mut commands).is_empty());

        // Startup link in demo mode works without a worker.
        let mut demo = App::demo();
        demo.startup_target = Some("https://matrix.to/#/@alice:example.org".into());
        demo.maybe_open_startup_target();
        assert!(demo.startup_target.is_none());
        assert!(matches!(
            &demo.modal,
            Some(Modal::UserInfo(popup)) if popup.user_id == "@alice:example.org"
        ));
    }

    #[test]
    fn detached_banner_counts_new_messages_and_ignores_notices_when_detached() {
        use crate::matrix::Notice;
        use crate::notify::NotifyMode;
        let (mut app, mut terminal, mut commands) = connected();
        app.notify_mode = NotifyMode::Terminal;
        app.rooms[0].messages = vec![remote("1", "ann", "live msg")];
        drain(&mut commands);

        let notice = |room: &str, thread: Option<&str>| {
            MatrixEvent::Notice(Notice {
                room_id: room.into(),
                room: "Alpha".into(),
                sender: "bob".into(),
                body: "ping".into(),
                highlight: false,
                thread: thread.map(str::to_owned),
            })
        };

        // Live view at bottom & focused: notice suppressed because message is on screen.
        app.on_matrix(notice("!a", None));
        assert!(app.take_notices().0.is_empty());

        // Jump to an unloaded message: detached slice opens at generation `g`.
        app.jump_to_event("!a".into(), "$old1".into(), None);
        let generation = app.next_gen;
        drain(&mut commands);
        app.on_matrix(detached_timeline(
            "!a",
            generation,
            "$old1",
            None,
            false,
            vec![
                remote("1", "bob", "old one"),
                Message {
                    item: Some(crate::model::ItemRef::Event("$old1".into())),
                    ..remote("2", "bob", "old target")
                },
            ],
        ));
        assert!(app.timeline.detached);
        assert_eq!(app.timeline.scroll, 0);

        // Even with scroll == 0 and window focused, a new live message triggers a notice
        // when viewing a detached slice (`!detached` is required for watching).
        app.on_matrix(notice("!a", None));
        assert_eq!(app.take_notices().0.len(), 1);

        // Stale generation DetachedNew is ignored; matching generation updates banner.
        app.on_matrix(MatrixEvent::DetachedNew {
            generation: generation - 1,
            count: 9,
        });
        assert_eq!(app.timeline.detached_new, 0);
        app.on_matrix(MatrixEvent::DetachedNew {
            generation,
            count: 3,
        });
        assert_eq!(app.timeline.detached_new, 3);
        redraw(&mut app, &mut terminal);
        find(&terminal, "viewing older messages · 3 new · End");

        // Pagination within the same detached slice preserves detached_new.
        app.on_matrix(detached_timeline(
            "!a",
            generation,
            "$old1",
            None,
            false,
            vec![remote("0", "bob", "older still")],
        ));
        assert_eq!(app.timeline.detached_new, 3);

        // Works identically inside a detached thread.
        app.jump_to_event("!a".into(), "$reply_old".into(), Some("$root".into()));
        let tgen = app.next_gen;
        app.on_matrix(detached_timeline(
            "!a",
            tgen,
            "$reply_old",
            Some("$root"),
            false,
            vec![Message {
                item: Some(crate::model::ItemRef::Event("$reply_old".into())),
                ..remote("3", "bob", "old reply")
            }],
        ));
        app.on_matrix(MatrixEvent::DetachedNew {
            generation: tgen,
            count: 2,
        });
        redraw(&mut app, &mut terminal);
        find(&terminal, "viewing older messages · 2 new · End");

        // Returning to live clears detached_new.
        app.perform(Action::JumpToNewest);
        assert_eq!(app.timeline.detached_new, 0);
    }

    #[test]
    fn room_list_quick_filters_combine_and_reset_on_esc_and_logout() {
        let (mut app, mut terminal, mut commands) = connected();
        let mut dm_fav = summary("!dmfav", "Alice", RoomCategory::Favourite, 1);
        dm_fav.direct = true;
        let mut dm_read = summary("!dm", "Dan", RoomCategory::Person, 0);
        dm_read.direct = true;
        let mut low_unread = summary("!low", "LowNews", RoomCategory::LowPriority, 4);
        low_unread.direct = false;
        let ch_unread = summary("!unread", "Rust", RoomCategory::Room, 2);
        let ch_open = summary("!open", "OpenChannel", RoomCategory::Room, 0);
        app.on_matrix(MatrixEvent::Rooms(vec![
            dm_fav, ch_open, dm_read, ch_unread, low_unread,
        ]));
        app.open_room(1); // OpenChannel (`!open`, read group room)
        drain(&mut commands);

        let names = |app: &App| -> Vec<String> {
            app.visible_rooms()
                .into_iter()
                .map(|i| app.rooms[i].name.clone())
                .collect()
        };
        assert_eq!(
            names(&app),
            ["Alice", "Dan", "OpenChannel", "Rust", "LowNews"]
        );

        // Alt-O ("Unread only"): keeps unread rooms + OpenChannel (active).
        app.on_event(key_mod(KeyCode::Char('o'), KeyModifiers::ALT));
        assert!(app.sidebar.unread_only);
        assert_eq!(names(&app), ["Alice", "OpenChannel", "Rust", "LowNews"]);

        // Alt-D ("People only"): combined AND filter -> direct unread (Alice) + OpenChannel (active).
        app.on_event(key_mod(KeyCode::Char('d'), KeyModifiers::ALT));
        assert!(app.sidebar.people_only);
        assert_eq!(names(&app), ["Alice", "OpenChannel"]);

        // Toggle Unread off via clicking chip -> People only (Alice in Favourites + Dan + OpenChannel).
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "● Unread");
        app.on_event(click(col + 2, row));
        assert!(!app.sidebar.unread_only);
        assert_eq!(names(&app), ["Alice", "Dan", "OpenChannel"]);

        // Combine with space + text filter.
        app.on_matrix(MatrixEvent::Spaces(vec![crate::matrix::SpaceSummary {
            id: "!sp".into(),
            name: "Friends".into(),
            level: 0,
            rooms: vec!["!dmfav".into(), "!open".into()],
            ..Default::default()
        }]));
        app.select_space(Some(0));
        assert_eq!(names(&app), ["Alice", "OpenChannel"]);
        app.sidebar.filter.set("ali");
        assert_eq!(names(&app), ["Alice"]);
        app.sidebar.filter.clear();

        // Command palette toggles People off cleanly.
        app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
        type_text(&mut app, "Filter: People");
        app.on_event(key(KeyCode::Enter));
        assert!(!app.sidebar.people_only);

        // Narrow sidebar (inner.width < 18): compact indicator instead of chip strip.
        app.sidebar.width = 16;
        app.perform(Action::FilterUnread);
        app.perform(Action::FilterPeople);
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(!screen.contains("● Unread"), "{screen}");
        find(&terminal, " UP");

        // Esc in sidebar resets quick filters and typed filter.
        app.sidebar.filter.set("rust");
        app.set_focus(Pane::Sidebar);
        app.on_event(key(KeyCode::Esc));
        assert!(app.sidebar.filter.is_empty());
        assert!(!app.sidebar.unread_only);
        assert!(!app.sidebar.people_only);

        // Unicode room names still filter case-insensitively and empty filter returns full order.
        app.select_space(None);
        app.rooms[0].name = "Übung".to_owned();
        app.sidebar.filter.set("üb");
        assert_eq!(names(&app), ["Übung"]);
        app.sidebar.filter.clear();
        assert_eq!(
            names(&app),
            ["Übung", "Dan", "OpenChannel", "Rust", "LowNews"]
        );

        // Session-only: reset_session clears quick filters, and Config ignores them.
        app.perform(Action::FilterUnread);
        app.perform(Action::FilterPeople);
        app.reset_session();
        assert!(!app.sidebar.unread_only);
        assert!(!app.sidebar.people_only);
        let cfg = Config::parse("unread_only = true\npeople_only = true\n").unwrap();
        let fresh = App::new(&cfg, PathBuf::new(), None);
        assert!(!fresh.sidebar.unread_only);
        assert!(!fresh.sidebar.people_only);
    }

    /// Forty rooms, for what depends on the place in a long list.
    fn many_rooms(name: &str) -> MatrixEvent {
        let rooms = (0..40).map(|n| {
            let id = format!("!{name}{n}");
            summary(&id, &format!("{name} {n:02}"), RoomCategory::Room, 0)
        });
        MatrixEvent::Rooms(rooms.collect())
    }

    /// What was looked for among the rooms of a session is nothing to the next one, which
    /// would list only what it matches.
    #[test]
    fn the_filter_of_the_room_list_goes_with_its_session() {
        let (mut app, mut terminal, _commands) = connected();
        app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
        type_text(&mut app, "alpha");
        assert_eq!(app.visible_rooms().len(), 1);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(!screen.contains("alpha"), "{screen}");
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@other:example.org".into(),
        });
        app.on_matrix(many_rooms("Harbour"));
        assert_eq!(app.visible_rooms().len(), 40);
    }

    /// Nor is the place in its list, far down as it may have been.
    #[test]
    fn the_next_session_begins_at_the_top_of_its_room_list() {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(many_rooms("Garden"));
        app.set_focus(Pane::Sidebar);
        for _ in 0..35 {
            app.on_event(key(KeyCode::Down));
        }
        redraw(&mut app, &mut terminal);
        assert!(app.sidebar.cursor > 0 && app.sidebar.scroll > 0);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@other:example.org".into(),
        });
        app.on_matrix(many_rooms("Harbour"));
        assert_eq!(app.cursor_room(), app.open_index());
        redraw(&mut app, &mut terminal);
        find(&terminal, "Harbour 00");
    }

    #[test]
    fn space_unread_counts_subspaces_muted_shared_other_indicator_and_palette() {
        use crate::matrix::SpaceSummary;
        let (mut app, mut terminal, _commands) = connected();
        let r_parent = summary("!rp", "ParentRoom", RoomCategory::Room, 2);
        let mut r_sub = summary("!rs", "SubRoom", RoomCategory::Room, 3);
        r_sub.mention = true;
        let mut r_muted = summary("!rm", "MutedRoom", RoomCategory::Room, 9);
        r_muted.muted = true;
        r_muted.mention = true;
        let r_shared = summary("!rsh", "SharedRoom", RoomCategory::Room, 4);
        let mut r_marked = summary("!rmk", "MarkedRoom", RoomCategory::LowPriority, 0);
        r_marked.marked_unread = true;
        let mut r_direct_low = summary("!dl", "Dana", RoomCategory::LowPriority, 0);
        r_direct_low.direct = true;
        r_direct_low.marked_unread = true;

        app.on_matrix(MatrixEvent::Rooms(vec![
            r_parent,
            r_sub,
            r_muted,
            r_shared,
            r_marked,
            r_direct_low,
        ]));
        app.on_matrix(MatrixEvent::Spaces(vec![
            // Parent Work lists !rp AND !rs directly; Team also lists !rs and !rm and !rsh -> !rs must not double-count, !rm is muted!
            SpaceSummary {
                id: "!work".into(),
                name: "Work".into(),
                level: 0,
                rooms: vec!["!rp".into(), "!rs".into()],
                ..Default::default()
            },
            SpaceSummary {
                id: "!team".into(),
                name: "Team".into(),
                level: 1,
                rooms: vec!["!rs".into(), "!rm".into(), "!rsh".into()],
                ..Default::default()
            },
            // Second top-level space Play shares !rsh and contains marked-unread !rmk.
            SpaceSummary {
                id: "!play".into(),
                name: "Play".into(),
                level: 0,
                rooms: vec!["!rsh".into(), "!rmk".into()],
                ..Default::default()
            },
        ]));

        // Work (level 0): !rp(2) + !rs(3,@) + !rsh(4) = 9, mention = true (!rm muted excluded, !rs counted once!).
        assert_eq!(
            app.space_unread(0),
            crate::model::SpaceUnread {
                unread: true,
                notifications: 9,
                mention: true,
            }
        );
        // Team (sub-space): !rs(3,@) + !rsh(4) = 7, mention = true.
        assert_eq!(
            app.space_unread(1),
            crate::model::SpaceUnread {
                unread: true,
                notifications: 7,
                mention: true,
            }
        );
        // Play (level 0): !rsh(4) + !rmk(marked, 0) = 4, unread = true, mention = false (!rsh counts in BOTH Work and Play!).
        assert_eq!(
            app.space_unread(2),
            crate::model::SpaceUnread {
                unread: true,
                notifications: 4,
                mention: false,
            }
        );

        // Selecting Work: other_spaces_unread sees !rmk (marked_unread, 0 notifications -> unread: true), ignores Team rooms already in Work!
        app.select_space(Some(0));
        assert_eq!(
            app.other_spaces_unread(),
            crate::model::SpaceUnread {
                unread: true,
                notifications: 0,
                mention: false,
            }
        );
        redraw(&mut app, &mut terminal);
        find(&terminal, "◂ Work 9 ▸ •");

        // Selecting Play: other spaces (!rp 2 + !rs 3,@) -> 5 unread + mention indicator "+5".
        app.select_space(Some(2));
        assert_eq!(
            app.other_spaces_unread(),
            crate::model::SpaceUnread {
                unread: true,
                notifications: 5,
                mention: true,
            }
        );
        redraw(&mut app, &mut terminal);
        find(&terminal, "◂ Play 4 ▸ +5");

        // All rooms: no "other" indicator.
        app.select_space(None);
        assert!(!app.other_spaces_unread().unread);

        // Command palette shows spaces with unread counts and switches to Work › Team.
        app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
        redraw(&mut app, &mut terminal);
        type_text(&mut app, "Work Team");
        redraw(&mut app, &mut terminal);
        find(&terminal, "7 unread · @");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.space_name().as_deref(), Some("Work › Team"));
    }

    /// The net for a field added later: the whole app, filled with recognisable private
    /// things and with one popup after another open, says none of them in `Debug`.
    #[test]
    fn the_debug_output_of_the_app_holds_nothing_private() {
        const PRIVATE: &[&str] = &[
            "hidden-room",
            "Secret Garden",
            "#garden",
            "@alice",
            "Alice Hidden",
            "@bob",
            "Bob Hidden",
            "$launch",
            "launch codes",
            "private.example",
            "needle",
            "my private draft",
            "my private message",
            "more lines",
            "garden filter",
            "typed into",
            "copied secret",
            "toast about",
            "/home/alice",
            "raise-alice",
            "@self-secret",
            "@troll",
            "!space-secret",
            "Space Secret",
            "Hush",
            "secret_recent",
            "🐙",
            "🦄",
            "MediumDark",
            "LEHV6nWB2yk8pyo0adR*.7kCMdnj",
        ];
        let mut app = App::demo();
        let (handle, _commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        // A list of saved messages with all that goes with it: an entry in a thread
        // with a reminder, its file, a notification on its way, a question asked.
        let kept = crate::saved::SavedItem {
            room_id: "!hidden-room:private.example".into(),
            event_id: "$launch".into(),
            thread: Some("$launch-root".into()),
            saved_at: 1,
            remind_at: Some(2),
            done: false,
        };
        app.bookmarks.store.add(kept.clone()).unwrap();
        app.bookmarks.stored = true;
        app.bookmarks.waiting.push(crate::saved::Waiting {
            request: 1,
            items: vec![kept],
            since: Instant::now(),
        });
        app.bookmarks.notices.push(crate::notify::DueReminder {
            notice: crate::matrix::Notice {
                room_id: "!hidden-room:private.example".into(),
                room: "Secret Garden".into(),
                sender: "Alice Hidden".into(),
                body: "launch codes".into(),
                highlight: false,
                thread: None,
            },
            event: Some(("$launch".into(), None)),
            count: 1,
        });
        app.bookmarks.confirm = Some((
            ("!hidden-room:private.example".into(), "$launch".into()),
            Instant::now(),
        ));
        app.user_id = Some("@self-secret:example.org".into());
        app.recent_emoji = crate::emoji::RecentEmoji::for_owner("@self-secret:example.org");
        app.recent_emoji.record_unicode("🐙");
        app.recent_emoji
            .record_custom("secret_recent", "mxc://private.example/secret_recent");
        app.own_profile = Some(crate::matrix::OwnProfile {
            display_name: Some("Hush Self".into()),
            avatar: Some("mxc://private.example.org/me".into()),
            room_names: Default::default(),
        });
        let message = |id: &str, sender: &str, sender_id: &str, body: &str| Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}:example.org"))),
            sender: sender.to_owned(),
            sender_id: Some(sender_id.to_owned()),
            body: body.to_owned(),
            html: Some(format!("<b>{body}</b>")),
            ..Message::default()
        };
        // An old room left out of the list as replaced, which the app keeps all the same.
        app.on_matrix(MatrixEvent::Rooms(vec![
            RoomSummary {
                lineage: crate::replaced::Lineage {
                    tombstoned: true,
                    successor: Some("!hidden-room-new:private.example".into()),
                    reason: Some("Hush, we moved".into()),
                    ..Default::default()
                },
                ..summary(
                    "!hidden-room-old:private.example",
                    "Secret Garden",
                    RoomCategory::Room,
                    0,
                )
            },
            RoomSummary {
                lineage: crate::replaced::Lineage {
                    predecessor: Some("!hidden-room-old:private.example".into()),
                    predecessor_via: vec!["private.example".into()],
                    ..Default::default()
                },
                ..summary(
                    "!hidden-room-new:private.example",
                    "Secret Garden",
                    RoomCategory::Room,
                    0,
                )
            },
        ]));
        assert!(app.is_left_out("!hidden-room-old:private.example"));
        let mut room = Room::new("!hidden-room:example.org", "Secret Garden", RoomKind::Room);
        room.alias = Some("#garden:example.org".into());
        room.lineage = crate::replaced::Lineage {
            tombstoned: true,
            successor: Some("!hidden-room-next:private.example".into()),
            reason: Some("Hush".into()),
            predecessor: Some("!hidden-room-before:private.example".into()),
            predecessor_via: vec!["private.example".into()],
        };
        room.messages = vec![
            message(
                "launch",
                "Alice Hidden",
                "@alice:example.org",
                "the launch codes are at https://private.example.org/plans",
            ),
            message(
                "needle",
                "Bob Hidden",
                "@bob:example.org",
                "needle in the haystack",
            ),
            // One that is drawn big.
            Message {
                html: None,
                ..message("unicorns", "Alice Hidden", "@alice:example.org", "🦄🦄")
            },
        ];
        app.set_text_sizing(true);
        // A picture on its way, with the blurred preview its sender gave.
        room.messages[1].image = Some(crate::model::ImageInfo {
            name: "needle.png".into(),
            blurhash: crate::images::BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
            ..crate::images::testing::remote_image("mxc://private.example/needle", None)
        });
        assert!(
            room.messages[1]
                .image
                .as_ref()
                .is_some_and(|image| image.blurhash.is_some())
        );
        app.images = crate::images::ImageStore::new(crate::images::testing::kitty());
        app.rooms = vec![room];
        app.active = 0;
        app.spaces = vec![crate::matrix::SpaceSummary {
            id: "!space-secret:example.org".into(),
            name: "Space Secret".into(),
            level: 0,
            rooms: vec!["!hidden-room:example.org".into()],
            children: vec!["!hidden-room:example.org".into()],
            can_edit: true,
        }];
        app.link_previews = crate::config::LinkPreviews::All;
        app.skin_tone = crate::emoji::SkinTone::MediumDark;
        app.download_dir = "/home/alice/Downloads".into();
        app.notification_click_command = Some("raise-alice-terminal".into());
        app.pending_copy = Some(zeroize::Zeroizing::new("copied secret".into()));
        app.toast = Some(("toast about Secret Garden".into(), Instant::now()));
        app.ignored_users.insert("@troll:example.org".into());
        app.timeline.marked_read = Some("$needle:example.org".into());
        app.sidebar.filter.set("garden filter");
        // A translation under a message, and the commands and files that make notes.
        app.notes.notes.set(
            "$launch:example.org",
            crate::notes::NoteKind::Translation,
            crate::notes::NoteState::Done("the launch codes, translated".into()),
        );
        app.notes.transcribe_command = "/home/alice/bin/hear".into();
        app.notes.transcribe_model = "/home/alice/model.bin".into();
        app.notes.translate_command = "raise-alice-translate --key Hush".into();
        app.notes.translate_language = "Hush".into();
        // The window title as written, and what the doctor keeps.
        assert!(app.take_window_title().is_some());
        app.found.key_problems = 2;
        app.found.ignored_settings = vec!["mouse".into()];
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        // Lays out the messages: the row cache and the link previews fill.
        redraw(&mut app, &mut terminal);
        assert!(app.row_cache.is_some());

        // A big file on its way, with a caption, in answer to a message; and one that
        // failed, for a reason the server gave.
        let film = crate::upload::Chosen {
            source: crate::files::Source::Picked(crate::files::PickedFile::from_bytes(
                "/home/alice/launch codes.mov",
                "video/quicktime",
                vec![0; 9],
            )),
            name: "launch codes.mov".into(),
            size: 9,
        };
        let scope = ("!hidden-room:example.org".to_owned(), None);
        let caption = crate::format::parse("my private draft about the garden");
        app.queue_big_upload(&scope, &film, Some(caption), Some("$launch".into()), None);
        app.queue_big_upload(&scope, &film, None, None, None);
        app.pump_big_uploads();
        app.show_big_uploads();
        app.waited.waits = Some((
            crate::matrix::Waited {
                rooms: vec![("!hidden-room:private.example".into(), 1)],
                ..Default::default()
            },
            Instant::now(),
        ));
        app.on_big_upload(crate::matrix::BigUploadUpdate {
            upload: 2,
            attempt: 1,
            state: crate::matrix::BigUploadState::Failed("private.example said no".into()),
        });
        let mut shown = Vec::new();
        // A draft, and a mention being completed in it.
        app.on_room_members(
            "!hidden-room:example.org".into(),
            vec![crate::complete::Member {
                user_id: "@alice:example.org".into(),
                display_name: "Alice Hidden".into(),
            }],
            true,
        );
        app.focus = Pane::Composer;
        type_text(&mut app, "my private draft @Ali");
        assert!(app.complete.active.is_some());
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.on_event(key(KeyCode::Esc));
        // The same draft as the browser's emoji window shows it.
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::OpenEmoji);
        let line = app.browser_emoji_state().and_then(|state| state.draft());
        assert!(line.as_ref().is_some_and(|line| !line.is_empty()));
        shown.push(format!("{app:?} {line:?}"));
        app.modal = None;
        app.set_platform(crate::platform::Platform::Terminal);
        // A draft from the store above what was typed, not looked at yet.
        if let Some((room_id, thread)) = app.attach_scope() {
            app.on_stored_draft(room_id, thread, "my private draft of before".into());
        }
        assert!(app.unseen_draft_in_composer().is_some());
        // A message on its way keeps its text until the worker has it queued.
        if let Some(scope) = app.attach_scope() {
            let send = app.drafts.next_send();
            app.hand_draft(
                drafts::Hand::Text(send),
                scope,
                "my private draft handed".into(),
            );
        }
        assert!(app.texts_out());
        assert!(app.reload_loses().message);
        let app_dbg = format!("{app:?}");
        assert!(app_dbg.contains("skin_tone_set: true"), "{app_dbg}");
        shown.push(app_dbg);

        app.set_crash_note(Some(crate::crash::format_note(
            crate::platform::Platform::Terminal,
            crate::crash::CrashPart::Ui,
            Some("717c556 (release)"),
            Some("x86_64-unknown-linux-gnu"),
            Some("engine/src/app.rs"),
            Some(42),
            Some(1_797_430_925),
        )));
        // One popup after another; where it takes text, something is typed into it.
        for (action, takes_text) in [
            (Action::Search, true),
            (Action::ContextMenu, false),
            (Action::OpenPalette, true),
            (Action::RoomInfo, false),
            (Action::UserInfo, false),
            (Action::MessageDetails, false),
            (Action::OpenPinned, false),
            (Action::SaveForLater, false),
            (Action::OpenSaved, false),
            (Action::RemindMe, true),
            (Action::OpenThreads, true),
            (Action::NewRoom, false),
            (Action::React, true),
            (Action::ForwardMessage, true),
            (Action::Doctor, false),
            (Action::ShowCrashNote, false),
            (Action::ReadNotice, false),
            (Action::ArchiveRoom, false),
            (Action::OpenGallery, false),
        ] {
            app.modal = None;
            app.focus = Pane::Timeline;
            app.timeline.selected = Some(0);
            app.perform(action);
            if takes_text {
                type_text(&mut app, "needle");
            }
            shown.push(format!("{app:?} {:?}", app.text_focus()));
        }
        // Someone whose identity changed, their list, and an acceptance on its way.
        app.modal = None;
        let room = app.room().map(|room| room.id.clone()).unwrap_or_default();
        let watch = app.identities.watch(room);
        let key = Some(crate::identity::IdentityKey([213; 32]));
        app.identities.listed(
            watch,
            vec![
                crate::identity::ChangedPerson::new(
                    "@bob:private.example".into(),
                    Some("Bob Hidden"),
                    false,
                    Warning::Changed,
                )
                .with_key(key),
            ],
            1,
        );
        app.perform(Action::IdentityChanges);
        app.identities.settle();
        assert!(matches!(app.modal, Some(Modal::Identities(_))));
        app.perform(Action::AcceptIdentity);
        assert_eq!(app.identities.pending.len(), 1);
        redraw(&mut app, &mut terminal);
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.modal = Some(Modal::Settings(SettingsMenu {
            editing: Some(LineEdit::from("/home/alice/elsewhere")),
            ..SettingsMenu::default()
        }));
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.modal = Some(Modal::Login(LoginForm::reauth(
            crate::matrix::ReauthTarget {
                homeserver: "https://private.example.org".into(),
                user_id: "@self-secret:example.org".into(),
                device_id: "Hush".into(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            "Session of @self-secret expired".into(),
        )));
        type_text(&mut app, "typed into the password");
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        // A login by a QR code: the code, the digits that are typed, what the page for
        // the approval shows.
        let code = crate::matrix::CodeData(b"Hush Hush Hush".to_vec());
        for step in [
            crate::matrix::QrLoginStep::Code(code),
            crate::matrix::QrLoginStep::Approve {
                user_code: Some("Hush".into()),
            },
            crate::matrix::QrLoginStep::Scanned,
        ] {
            let mut form = LoginForm::new(None);
            form.show_code(crate::qr_login::QrLogin::new(1));
            app.modal = Some(Modal::Login(form));
            app.on_matrix(MatrixEvent::LoginQr { request: 1, step });
            type_text(&mut app, "73");
            shown.push(format!("{app:?} {:?}", app.text_focus()));
        }
        // (The two digits may also stand in a number of bytes: only the field is looked
        // at.)
        let digits = match &app.modal {
            Some(Modal::Login(form)) => form.code.as_ref().and_then(|code| code.digits()),
            _ => None,
        };
        let digits = digits.expect("the digits are typed");
        assert_eq!(digits.number(), Some(73));
        assert!(!format!("{:?}", digits.field).contains("73"));

        // A recovery key on its page, being saved under a private name, another
        // waiting to be shown, and a password typed for setting recovery up.
        let recovery_key = || {
            crate::recovery::ShownKey::new(
                crate::matrix::RecoveryKey::new("Hush Hush Hush".to_owned()),
                false,
                false,
            )
        };
        let mut shown_key = recovery_key();
        shown_key.save = Some(crate::recovery::SaveForm {
            path: LineEdit::from("/home/alice/key.txt"),
            focus: 0,
            request: None,
            error: Some("Could not save /home/alice/key.txt".into()),
        });
        shown_key.note = Some("Saved to /home/alice/key.txt".into());
        app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
            stage: crate::devices::KeysStage::Key(shown_key),
            focus: None,
        })));
        app.devices.pending_key = Some(recovery_key());
        // Its file, on its way to the browser.
        app.os_requests.push(OsRequest::DownloadSecret {
            name: "matrix-rat-recovery-key-Hush.txt".into(),
            text: zeroize::Zeroizing::new("Hush Hush Hush".into()),
        });
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.os_requests.clear();
        let mut form = crate::recovery::SetUpForm::new(false, false);
        form.step = crate::recovery::SetUpStep::Password {
            field: LineEdit::secret(),
            rejected: false,
        };
        app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
            stage: crate::devices::KeysStage::SetUp(form),
            focus: None,
        })));
        type_text(&mut app, "typed into the password");
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.devices.pending_key = None;
        // Catching messages while logged out: the recovery key typed there, offered to be
        // used right after it was made, or kept for a yes; and what went wrong.
        let recovery_key = || crate::matrix::RecoveryKey::new("Hush Hush Hush".to_owned());
        let mut typed = crate::catching::CatchForm::open(Some(crate::matrix::Catching::Off));
        if let Some(field) = typed.field_mut() {
            *field = LineEdit::from("Hush Hush Hush");
        }
        let mut loses = crate::catching::CatchForm::offer(recovery_key());
        loses.step = crate::catching::CatchStep::Loses {
            key: recovery_key(),
        };
        let mut failed = crate::catching::CatchForm::offer(recovery_key());
        failed.step = crate::catching::CatchStep::Failed("no answer from private.example".into());
        for form in [
            typed,
            crate::catching::CatchForm::offer(recovery_key()),
            loses,
            failed,
        ] {
            app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
                stage: crate::devices::KeysStage::Catch(form),
                focus: None,
            })));
            shown.push(format!("{app:?} {:?}", app.text_focus()));
        }

        // Pushes while closed: the gateway the server offers, the browser's language,
        // a subscription on its way, and a room a tapped notification named.
        app.push.wanted = true;
        app.set_push_support(crate::push::Support::Supported, "x-Hush");
        app.push.reset_session();
        app.on_push_offer_for_test(crate::push::Offer::read(
            br#"{"de.tergelius.matrix_rat.push": {
                "url": "https://private.example/_matrix/push/v1/notify",
                "vapid_public_key": "BAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc"
            }}"#,
        ));
        app.set_startup_room(Box::new(|room| room == "!hidden-room:private.example"));
        shown.push(format!("{app:?} {:?}", app.take_os_requests()));
        app.startup_room = None;

        // The settings of who gets into a room: the spaces of its join rule, one of them
        // unknown here, and what the server said when it was asked about the directory.
        let mut info = crate::manage::InfoPopup::new(
            "!hidden-room:private.example",
            "Secret Garden",
            RoomKind::Room,
        );
        info.settings_open = true;
        let allow = crate::matrix::RoomAllow {
            spaces: vec![
                crate::matrix::AllowedSpace {
                    id: "!space-secret:private.example".into(),
                    name: Some("Space Secret".into()),
                },
                crate::matrix::AllowedSpace {
                    id: "!space-secret-too:private.example".into(),
                    name: None,
                },
            ],
            others: 1,
            locked: None,
        };
        info.set_details(crate::matrix::RoomDetails {
            join_rule: Some(crate::matrix::RoomJoinRule::Restricted),
            settings_power: crate::matrix::RoomSettingsPower {
                can_join_rule: true,
                ..Default::default()
            },
            allow: allow.clone(),
            ..Default::default()
        });
        info.listed.set(Err("refused by private.example".into()));
        info.guests
            .set(Err("refused by private.example, too".into()));
        info.on_top = crate::manage::OnTop::Page(crate::manage::SettingSubview::JoinSpaces {
            rule: crate::matrix::RoomJoinRule::Restricted,
            rows: crate::manage::space_choices(&allow, []),
            selected: 0,
            focus: 0,
            error: Some("private.example said no".into()),
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        redraw(&mut app, &mut terminal);
        let Some(Modal::RoomInfo(info)) = &app.modal else {
            panic!("the info is gone")
        };
        let view = format!("{:?} {:?}", info.on_top.page(), info.details);
        assert!(view.contains("JoinSpaces"), "{view}");
        assert!(view.contains("2 spaces, 1 others"), "{view}");
        shown.push(view);
        shown.push(format!("{app:?} {:?}", app.text_focus()));

        // An invitation, with something to say about the identity of the person in it.
        let mut invitation = crate::manage::NewPopup::new(crate::manage::Stage::Invite);
        invitation.room = Some((
            "!hidden-room:private.example".into(),
            "Secret Garden".into(),
        ));
        invitation.user = LineEdit::from("@bob:private.example");
        invitation.past = Some(crate::matrix::PastMessages::Shareable);
        invitation.set_doubt(
            "@bob:private.example".into(),
            crate::matrix::Doubt::Changed(crate::matrix::IdentityKey::for_test("Hush")),
        );
        app.modal = Some(Modal::New(Box::new(invitation)));
        // (And a question about somebody, whichever window asks it.)
        let here = app.here().unwrap();
        let about = About::Row(crate::manage::Confirm::Remove(
            "@bob:private.example".into(),
        ));
        app.asking.ask(about, here, question::By::Press);
        let asks = format!("{app:?} {:?}", app.text_focus());
        assert!(asks.contains("About::Row"), "{asks}");
        shown.push(asks);
        let about = About::Raise {
            user_id: "@bob:private.example".into(),
            level: 100,
            for_good: true,
        };
        app.asking.ask(about, here, question::By::Press);
        let asks = format!("{app:?}");
        assert!(asks.contains("About::Raise"), "{asks}");
        shown.push(asks);
        // The first message to somebody, while the chat is made and after that failed.
        let mut chat = crate::manage::NewPopup::new(crate::manage::Stage::Direct);
        chat.user = LineEdit::from("@bob:private.example");
        chat.busy = Some("Starting the chat…");
        app.modal = Some(Modal::New(Box::new(chat)));
        type_text(&mut app, "my private message");
        app.on_event(InputEvent::Paste("two\nmore lines".into()));
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        let Some(Modal::New(chat)) = &mut app.modal else {
            panic!("the window is gone");
        };
        assert_eq!(&*chat.message, "my private messagetwo\nmore lines");
        chat.made = Some(("!hidden-room:private.example".into(), Instant::now()));
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        let Some(Modal::New(chat)) = &mut app.modal else {
            panic!("the window is gone");
        };
        chat.stop_waiting();
        chat.error = Some("Could not start the chat: private.example said no".into());
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        // Kept while nobody is logged in.
        app.keep_begun_chat("@alice:private.example");
        assert_eq!(app.offline_drafts.kept_chats.len(), 1);
        shown.push(format!("{app:?} {:?}", app.offline_drafts));
        app.offline_drafts.clear();
        // And what became of one, waiting to be told.
        app.tell_later
            .push_back("@bob:private.example: Identity changed".into());
        shown.push(format!("{app:?}"));
        app.tell_later.clear();

        // A waiting voice note, a draft playback, and a running recording with private
        // folders/commands: none of them leak into Debug.
        app.modal = None;
        let voice_dir =
            std::env::temp_dir().join(format!("matrix-rat-Hush-debug-{}", std::process::id()));
        std::fs::create_dir_all(&voice_dir).unwrap();
        app.audio.dir = Some(voice_dir.clone());
        app.audio.recorder_setting = "/home/alice/bin/Hush-rec".into();
        app.set_test_recorder(
            crate::audio::recorder::Tool::new(PathBuf::from("/home/alice/Hush-cap"), Vec::new()),
            crate::audio::recorder::Tool::new(PathBuf::from("/home/alice/Hush-enc"), Vec::new()),
        );
        app.set_test_player(crate::audio::Kind::Other, voice_dir.clone());
        app.perform(Action::RecordVoice);
        let _req = app.take_record_start();
        let temp_voice = crate::audio::TempAudio::voice(&voice_dir, b"OggS").unwrap();
        let voice_id = app.audio.next_id;
        app.on_recording(crate::audio::record::RecordUpdate {
            id: voice_id,
            event: crate::audio::record::RecordEvent::Done(
                crate::audio::record::Recording::from_file(
                    temp_voice,
                    Duration::from_secs(7),
                    vec![123, 456, 789],
                    4,
                    false,
                    false,
                ),
            ),
        });
        assert_eq!(app.attachments().len(), 1);
        app.perform(Action::PlayVoiceNote);
        let _play_req = app.take_audio_start().expect("draft player request");
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.stop_audio();
        app.perform(Action::RecordVoice);
        let _rec_req = app.take_record_start().expect("recording request");
        shown.push(format!("{app:?} {:?}", app.text_focus()));
        app.cancel_recording();
        let _ = app.clear_attachments();
        let _ = std::fs::remove_dir_all(&voice_dir);

        // A thread, with the room's draft put aside.
        app.modal = None;
        app.composer.set_text("my private draft");
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(1);
        app.perform(Action::OpenThread);
        assert!(app.threads.open.is_some());
        shown.push(format!("{app:?} {:?}", app.text_focus()));

        let all = shown.join("\n");
        for popup in [
            "Search(",
            "Menu(",
            "Palette(",
            "RoomInfo(",
            "UserInfo(",
            "Details(",
            "Pinned(",
            "Saved(",
            "Threads(",
            "New(",
            "Emoji(",
            "Settings(",
            "Login(",
            "Doctor(",
            "Collect(",
            "Gallery(",
        ] {
            assert!(all.contains(popup), "{popup} never open in {all}");
        }
        // What the doctor and the window title keep is no more than counts, switches
        // and our own setting names.
        assert!(all.contains("title_written: Some(\"matrix-rat"), "{all}");
        assert!(all.contains("found: Found {"), "{all}");
        assert!(all.contains("bookmarks: SavedState {"), "{all}");
        // What a shell's own text field is told, for the composer, the popups' fields
        // and a password.
        assert!(all.contains("TextFocus { kind: Composer"), "{all}");
        assert!(all.contains("TextFocus { kind: Line"), "{all}");
        assert!(all.contains("TextFocus { kind: Secret"), "{all}");
        for text in &shown {
            for private in PRIVATE {
                assert!(!text.contains(private), "{private} in {text}");
            }
        }
    }

    #[test]
    fn login_typing_and_pasting_clear_error() {
        let mut app = App::demo();
        let mut form = LoginForm::new(None);
        form.set_attempt_error("Could not find or reach that homeserver.".to_owned());
        app.modal = Some(Modal::Login(form));
        app.on_event(key(KeyCode::Char('m')));
        assert!(
            matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
            "typing did not clear login attempt error"
        );
        app.on_matrix(MatrixEvent::LoginFailed(
            "Could not find or reach that homeserver.".to_owned(),
        ));
        app.on_event(InputEvent::Paste("matrix.org".to_owned()));
        assert!(
            matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
            "pasting did not clear login attempt error"
        );

        // NeedLogin and blocked errors remain visible when typing or pasting.
        for form in [
            LoginForm::new(Some("Session ended.".to_owned())),
            LoginForm::blocked(crate::matrix::Hold::Keyring, "Keyring locked.".to_owned()),
        ] {
            let expected = form.error.clone();
            app.modal = Some(Modal::Login(form));
            app.on_event(key(KeyCode::Char('x')));
            assert!(
                matches!(&app.modal, Some(Modal::Login(f)) if f.error == expected),
                "typing cleared non-attempt login error {expected:?}"
            );
            app.on_event(InputEvent::Paste("example.org".to_owned()));
            assert!(
                matches!(&app.modal, Some(Modal::Login(f)) if f.error == expected),
                "pasting cleared non-attempt login error {expected:?}"
            );
        }
    }

    #[test]
    fn settings_enter_while_selected_offscreen_only_reveals_it() {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.modal = Some(Modal::Settings(SettingsMenu::for_platform(
            false,
            crate::platform::Platform::Browser,
        )));
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        let initial_theme = app.theme.name.clone();
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.current() == Setting::Theme && menu.selected_visible
        ));

        // Swipe down so Theme scrolls out of view; Enter only reveals it without changing it.
        app.on_event(InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 20,
        });
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if !menu.selected_visible
        ));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.theme.name, initial_theme);
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.selected_visible
        ));

        // Same for Right: first press reveals, second press changes.
        app.on_event(InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 20,
        });
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if !menu.selected_visible
        ));
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.theme.name, initial_theme);
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.selected_visible
        ));
        app.on_event(key(KeyCode::Right));
        assert_ne!(app.theme.name, initial_theme);

        // Log out offscreen: first Enter only reveals it, second asks, third logs out.
        let (handle, mut rx) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.modal = Some(Modal::Settings(SettingsMenu::select_on(
            Setting::Logout,
            false,
            crate::platform::Platform::Browser,
        )));
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.current() == Setting::Logout && menu.selected_visible
        ));
        app.on_event(InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: -200,
        });
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if !menu.selected_visible
        ));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.window_asks(), None);
        assert!(rx.try_recv().is_err());
        redraw(&mut app, &mut terminal);
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.selected_visible
        ));
        assert_eq!(app.window_asks(), None);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.window_asks(), Some(question::About::Logout));
        let mut sent_logout = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, MatrixCmd::Logout) {
                sent_logout = true;
            }
        }
        assert!(!sent_logout, "first visible Enter must only ask");
        redraw(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Enter));
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, MatrixCmd::Logout) {
                sent_logout = true;
            }
        }
        assert!(sent_logout, "second visible Enter did not send Logout");
    }

    #[test]
    fn settings_swipe_scrolls_by_visual_row_without_wrapping() {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.modal = Some(Modal::Settings(SettingsMenu::for_platform(
            false,
            crate::platform::Platform::Browser,
        )));
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        let draw_text = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
            redraw(app, terminal);
            let buf = terminal.backend().buffer();
            (0..23)
                .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let initial = draw_text(&mut app, &mut terminal);
        assert!(initial.contains("Theme"), "{initial}");

        app.on_event(InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 1,
        });
        let _ = draw_text(&mut app, &mut terminal);
        match &app.modal {
            Some(Modal::Settings(menu)) => assert_eq!(menu.scroll, 1),
            other => panic!("expected settings modal: {other:?}"),
        }

        // Swiping far down clamps at the bottom and never wraps back to Theme.
        app.on_event(InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 200,
        });
        let bottom = draw_text(&mut app, &mut terminal);
        assert!(bottom.contains("Log out"), "{bottom}");
        assert!(!bottom.contains("Appearance"), "{bottom}");

        // Pressing Down reveals the selected setting again.
        app.on_event(key(KeyCode::Down));
        let after_down = draw_text(&mut app, &mut terminal);
        let selected_label = match &app.modal {
            Some(Modal::Settings(menu)) => {
                assert!(
                    menu.scroll < 10,
                    "expected scroll near top, got {}",
                    menu.scroll
                );
                menu.current().label()
            }
            other => panic!("expected settings modal: {other:?}"),
        };
        assert!(after_down.contains(selected_label), "{after_down}");

        // Swiping far up clamps cleanly at 0.
        app.on_event(InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: -200,
        });
        let _ = draw_text(&mut app, &mut terminal);
        match &app.modal {
            Some(Modal::Settings(menu)) => assert_eq!(menu.scroll, 0),
            other => panic!("expected settings modal: {other:?}"),
        }
    }

    #[test]
    fn setting_text_edit_only_writes_download_dir_for_download_dir() {
        let mut app = App::demo();
        app.download_dir = "/tmp/original-downloads".to_owned();

        // Editing DownloadDir writes download_dir as before.
        app.perform_setting(Setting::DownloadDir);
        let Some(Modal::Settings(menu)) = &mut app.modal else {
            panic!("expected settings modal");
        };
        assert_eq!(
            menu.editing.as_ref().map(LineEdit::as_str),
            Some("/tmp/original-downloads")
        );
        menu.editing = Some(LineEdit::from("/tmp/new-downloads"));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.download_dir, "/tmp/new-downloads");
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.editing.is_none()
        ));

        // Submitting text on a non-text setting must not fall through into download_dir.
        let mut menu = SettingsMenu::select(Setting::Theme, app.has_theme_pair());
        menu.editing = Some(LineEdit::from("/tmp/wrong-setting"));
        app.modal = Some(Modal::Settings(menu));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.download_dir, "/tmp/new-downloads");
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.editing.is_none()
        ));
    }

    #[test]
    fn nudge_sync_sends_command_only_when_connected_and_logged_in() {
        let mut app = App::demo();
        // Demo (no worker): no-op.
        app.nudge_sync();

        let (handle, mut commands) = MatrixHandle::for_test();
        app.connect_for_test(handle);
        app.nudge_sync();
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::NudgeSync)));

        // Logged out: no-op.
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(app.is_logged_out());
        app.nudge_sync();
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn has_dismissible_overlay_tracks_overlays_and_excludes_idle_login() {
        let mut app = App::demo();
        assert!(!app.has_dismissible_overlay());

        // Help counts as dismissible.
        app.help_open = true;
        assert!(app.has_dismissible_overlay());
        app.help_open = false;
        assert!(!app.has_dismissible_overlay());

        // Toast modal counts as dismissible.
        app.open_modal(Modal::Toast(crate::modal::ToastPopup::new("hello")));
        assert!(app.has_dismissible_overlay());
        app.close_modal();
        assert!(!app.has_dismissible_overlay());

        // Idle login screen is not dismissible (Android Back leaves the tab normally).
        app.open_modal(Modal::Login(LoginForm::new(None)));
        assert!(!app.has_dismissible_overlay());

        // Reauth logout offer or in-flight login IS dismissible so Back cancels it.
        let target = crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEVICE".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        };
        app.open_modal(Modal::Login(LoginForm::reauth(target, String::new())));
        assert!(!app.has_dismissible_overlay());
        app.set_window_asks(Some(question::About::LogoutAtLogin));
        assert!(app.has_dismissible_overlay());

        let mut busy = LoginForm::new(None);
        busy.busy = Some("Signing in…".to_owned());
        app.open_modal(Modal::Login(busy));
        assert!(app.has_dismissible_overlay());

        // Composer completion popup counts as dismissible.
        app.modal = None;
        app.focus = Pane::Composer;
        app.complete.active = Some(crate::complete::Completion {
            kind: crate::complete::Kind::Command,
            range: 0..1,
            items: vec![],
            selected: 0,
        });
        assert!(app.has_dismissible_overlay());
    }

    /// The terminal asks the worker to see to the sync when its window comes back after
    /// a while away (gently: a sync that answered within a long poll is left as it is),
    /// and when the clocks say the machine slept or the app was stopped (the worker's
    /// timers, its watchdog's too, stood still meanwhile); not for a short blur, a steady
    /// clock, or a wall clock set back.
    #[test]
    fn the_terminal_sees_to_the_sync_after_time_away_and_after_a_sleep() {
        let (mut app, _terminal, mut commands) = connected();
        let count = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            let seen = drain(commands);
            let of = |name: &str| seen.iter().filter(|command| *command == name).count();
            (of("NudgeSyncAfterFocus"), of("NudgeSync"))
        };
        count(&mut commands);
        app.on_event(InputEvent::FocusLost);
        app.on_event(InputEvent::FocusGained);
        assert_eq!(count(&mut commands), (0, 0), "a short blur");
        app.on_event(InputEvent::FocusLost);
        app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(31));
        assert!(app.focus_lost_at.is_some());
        app.on_event(InputEvent::FocusGained);
        assert_eq!(count(&mut commands), (1, 0), "back after half a minute");

        let mono = Instant::now();
        let wall = crate::time::SystemTime::now();
        let ms = Duration::from_millis;
        app.clock_seen = None;
        app.clock_tick(mono, wall);
        app.clock_tick(mono + ms(250), wall + ms(250));
        assert_eq!(count(&mut commands), (0, 0), "a steady clock");
        // The machine slept ten minutes: the monotonic clock stood still.
        app.clock_tick(mono + ms(500), wall + Duration::from_secs(600));
        assert_eq!(count(&mut commands), (0, 1), "after a sleep");
        // The app was stopped for a minute: both clocks went on, no tick came.
        app.clock_tick(mono + ms(60_500), wall + Duration::from_secs(660));
        assert_eq!(count(&mut commands), (0, 1), "after a stop");
        // The wall clock was set back an hour.
        app.clock_tick(mono + ms(60_750), wall);
        assert_eq!(count(&mut commands), (0, 0), "a clock set back");
    }

    /// The browser has its own (page shown again, back online): neither the focus nor the
    /// clocks nudge there, and the clocks are not even read. Logged out, nothing is sent.
    #[test]
    fn the_sync_is_left_alone_by_the_browser_a_logged_out_app_and_a_stopped_worker() {
        let (mut app, _terminal, mut commands) = connected();
        let ms = Duration::from_millis;
        app.set_platform(crate::platform::Platform::Browser);
        drain(&mut commands);
        app.on_event(InputEvent::FocusLost);
        app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
        app.on_event(InputEvent::FocusGained);
        app.clock_seen = None;
        app.on_tick();
        assert!(
            app.clock_seen.is_none(),
            "the browser reads no clock for this"
        );
        let (mono, wall) = (Instant::now(), crate::time::SystemTime::now());
        app.clock_tick(mono, wall);
        app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
        assert!(
            !drain(&mut commands)
                .iter()
                .any(|c| c.starts_with("NudgeSync")),
            "the browser"
        );

        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        drain(&mut commands);
        app.on_event(InputEvent::FocusLost);
        app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
        app.on_event(InputEvent::FocusGained);
        app.clock_seen = None;
        app.clock_tick(mono, wall);
        app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
        assert!(
            !drain(&mut commands)
                .iter()
                .any(|c| c.starts_with("NudgeSync")),
            "logged out"
        );

        let (mut app, _terminal, mut commands) = connected();
        app.worker_state = WorkerState::Stopped;
        drain(&mut commands);
        app.on_event(InputEvent::FocusLost);
        app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
        app.on_event(InputEvent::FocusGained);
        app.clock_seen = None;
        app.clock_tick(mono, wall);
        app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
        assert!(
            !drain(&mut commands)
                .iter()
                .any(|c| c.starts_with("NudgeSync")),
            "the worker stopped"
        );

        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::SessionRestarting);
        drain(&mut commands);
        app.on_event(InputEvent::FocusLost);
        app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
        app.on_event(InputEvent::FocusGained);
        app.clock_seen = None;
        app.clock_tick(mono, wall);
        app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
        assert!(
            !drain(&mut commands)
                .iter()
                .any(|c| c.starts_with("NudgeSync")),
            "the session starting again"
        );
    }

    #[test]
    fn pause_and_resume_sync_send_commands_only_when_connected_and_logged_in() {
        let mut app = App::demo();
        app.pause_sync();
        app.resume_sync();

        let (handle, mut commands) = MatrixHandle::for_test();
        app.connect_for_test(handle);
        app.pause_sync();
        app.resume_sync();
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::PauseSync)));
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::ResumeSync)));

        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(app.is_logged_out());
        app.pause_sync();
        app.resume_sync();
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn active_room_call_renders_sidebar_mark_timeline_banner_and_opens_link() {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        let mut s = summary("!call:example.org", "Standup", RoomCategory::Room, 0);
        s.call_participants = 2;
        app.on_matrix(MatrixEvent::Rooms(vec![s]));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!call:example.org".into(),
            generation: app.generation,
            messages: vec![Message {
                id: "m1".into(),
                sender: "alice".into(),
                body: "hello".into(),
                day: "Today".into(),
                time: "10:00".into(),
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        });
        while commands.try_recv().is_ok() {}

        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(screen.contains("● call"), "{screen}");
        assert!(screen.contains("call in progress · 2 people"), "{screen}");
        assert!(screen.contains("Open call"), "{screen}");
        let baseline_page = app.timeline.page;

        // Clicking `Open call` sends OpenCallLink.
        let open_rect = app
            .hits
            .rect_of(HitId::Do(Action::OpenCall))
            .expect("Open call button hit");
        app.on_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            open_rect.x + 1,
            open_rect.y,
        ));
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!call:example.org"
        ));

        // Pressing `V` in Timeline also triggers OpenCall.
        app.set_focus(Pane::Timeline);
        app.on_event(key(KeyCode::Char('V')));
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!call:example.org"
        ));

        // Verified matrix.to link emits OsRequest::Open; unsafe or error result shows safe toast.
        app.on_matrix(MatrixEvent::CallLink {
            room_id: "!call:example.org".into(),
            result: Ok("https://matrix.to/#/!call:example.org".into()),
        });
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::Open(
                "https://matrix.to/#/!call:example.org".to_owned()
            )]
        );
        app.on_matrix(MatrixEvent::CallLink {
            room_id: "!call:example.org".into(),
            result: Ok("javascript:alert(1)".into()),
        });
        assert!(app.take_os_requests().is_empty());
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Could not open call link")
        );

        // When the call ends, timeline viewport gains back the 1 banner row.
        let end_summary = summary("!call:example.org", "Standup", RoomCategory::Room, 0);
        app.on_matrix(MatrixEvent::Rooms(vec![end_summary]));
        redraw(&mut app, &mut terminal);
        let screen_after = screen_text(&terminal);
        assert!(!screen_after.contains("call in progress"));
        assert_eq!(app.timeline.page, baseline_page + 1);
    }

    #[test]
    fn ringing_call_notice_banner_decline_and_cross_device_stop() {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        app.notify_mode = crate::notify::NotifyMode::Terminal;
        app.window_focused = false;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        while commands.try_recv().is_ok() {}

        let ring = crate::matrix::RingingCall {
            room_id: "!b:example.org".into(),
            room_name: "Beta".into(),
            caller: "Bob".into(),
            event_id: "$ring1:example.org".into(),
        };
        app.on_matrix(MatrixEvent::CallRinging(ring));
        assert!(app.ringing_call.is_some());
        let palette = crate::palette::Palette::open(app.palette_context());
        assert!(palette.entries.iter().any(|e| {
            e.target == crate::palette::Target::Action(Action::OpenCall)
                && e.title == "Open call in browser"
                && e.enabled
        }));
        assert!(palette.entries.iter().any(|e| {
            e.target == crate::palette::Target::Action(Action::DeclineCall)
                && e.title == "Decline call"
                && e.enabled
        }));

        // Unfocused + notifications enabled + not DND -> emits OS/browser notice.
        let (notices, ..) = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].room_id, "!b:example.org");
        assert_eq!(notices[0].sender, "Bob");
        assert_eq!(notices[0].body, "Incoming call");

        // Open room is Alpha (`!a`), so cross-room ringing banner shows `in Beta`.
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(
            screen.contains("Incoming call from Bob in Beta"),
            "{screen}"
        );
        assert!(app.hits.rect_of(HitId::Do(Action::OpenCall)).is_some());
        let decline_rect = app
            .hits
            .rect_of(HitId::Do(Action::DeclineCall))
            .expect("Decline hit");

        // Clicking Decline clears ringing optimistically and sends MatrixCmd::DeclineCall.
        app.on_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            decline_rect.x + 1,
            decline_rect.y,
        ));
        assert!(app.ringing_call.is_none());
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::DeclineCall {
                ref room_id,
                ref event_id,
            }) if room_id == "!b:example.org" && event_id == "$ring1:example.org"
        ));
        app.on_matrix(MatrixEvent::CallDeclineResult {
            room_id: "!b:example.org".into(),
            event_id: "$ring1:example.org".into(),
            result: Ok(()),
        });
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Call declined")
        );

        // Focused window suppresses OS notice; CallStoppedRinging clears ringing from another device.
        app.window_focused = true;
        app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
            room_id: "!a:example.org".into(),
            room_name: "Alpha".into(),
            caller: "Carol".into(),
            event_id: "$ring2:example.org".into(),
        }));
        assert!(app.take_notices().0.is_empty());
        redraw(&mut app, &mut terminal);
        let same_room_screen = screen_text(&terminal);
        assert!(
            same_room_screen.contains("Incoming call from Carol"),
            "{same_room_screen}"
        );
        assert!(
            !same_room_screen.contains("Incoming call from Carol in Alpha"),
            "{same_room_screen}"
        );
        app.on_matrix(MatrixEvent::CallStoppedRinging {
            room_id: "!a:example.org".into(),
            event_id: "$ring2:example.org".into(),
        });
        assert!(app.ringing_call.is_none());

        // Focused with chat closed (room list on phone) shows a toast; OpenCall stops ringing.
        app.chat_closed = true;
        app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
            room_id: "!b:example.org".into(),
            room_name: "Beta".into(),
            caller: "Dave".into(),
            event_id: "$ring2b:example.org".into(),
        }));
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Incoming call from Dave in Beta")
        );
        app.perform(Action::OpenCall);
        assert!(app.ringing_call.is_none());
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!b:example.org"
        ));
        app.chat_closed = false;

        // Logout / account reset also clears ringing_call.
        app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
            room_id: "!a:example.org".into(),
            room_name: "Alpha".into(),
            caller: "Carol".into(),
            event_id: "$ring3:example.org".into(),
        }));
        assert!(app.ringing_call.is_some());
        app.reset_session();
        assert!(app.ringing_call.is_none());
    }

    #[test]
    fn incoming_call_toast_fires_whenever_banner_is_hidden_and_wide_banner_renders_buttons() {
        let mk_ring = |id: &str| crate::matrix::RingingCall {
            room_id: "!b:example.org".into(),
            room_name: "Beta".into(),
            caller: "Bob".into(),
            event_id: id.into(),
        };
        let setup = || {
            let (handle, mut commands) = MatrixHandle::for_test();
            let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
            app.notify_mode = crate::notify::NotifyMode::Terminal;
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:example.org".into(),
            });
            app.on_matrix(MatrixEvent::Rooms(vec![
                summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
                summary("!b:example.org", "Beta", RoomCategory::Room, 0),
            ]));
            while commands.try_recv().is_ok() {}
            app
        };

        // 1. One-pane sidebar focused -> toast shown.
        let mut app = setup();
        app.screen = Rect::new(0, 0, 40, 24);
        app.set_focus(Pane::Sidebar);
        assert!(!app.chat_in_sight());
        app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r1")));
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Incoming call from Bob in Beta")
        );

        // 2. Picture viewer open -> toast shown.
        let mut app = setup();
        app.screen = Rect::new(0, 0, 120, 30);
        app.set_focus(Pane::Timeline);
        app.images.open_viewer(&crate::model::ImageInfo {
            key: crate::model::DEMO_IMAGE.into(),
            source: crate::model::ImageSource::Demo,
            name: "pic.png".into(),
            caption: None,
            dimensions: Some((100, 100)),
            size: Some(10),
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        });
        assert!(!app.chat_in_sight());
        app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r2")));
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Incoming call from Bob in Beta")
        );

        // 3. Help overlay open -> toast shown.
        let mut app = setup();
        app.screen = Rect::new(0, 0, 120, 30);
        app.set_focus(Pane::Timeline);
        app.help_open = true;
        assert!(!app.chat_in_sight());
        app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r3")));
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Incoming call from Bob in Beta")
        );

        // 4. Modal open -> toast shown.
        let mut app = setup();
        app.screen = Rect::new(0, 0, 120, 30);
        app.set_focus(Pane::Timeline);
        app.perform(Action::OpenPalette);
        assert!(app.modal.is_some());
        assert!(!app.chat_in_sight());
        app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r4")));
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Incoming call from Bob in Beta")
        );

        // 5. Wide visible timeline -> banner drawn with Open call & Decline, no toast.
        let mut app = setup();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        redraw(&mut app, &mut terminal);
        assert!(app.chat_in_sight());
        app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r5")));
        assert!(app.toast.is_none());
        redraw(&mut app, &mut terminal);
        let screen = screen_text(&terminal);
        assert!(
            screen.contains("Incoming call from Bob in Beta"),
            "{screen}"
        );
        assert!(screen.contains(" Open call "), "{screen}");
        assert!(screen.contains(" Decline "), "{screen}");

        // 6. Unfocused -> OS notice emitted (and toast fires too when banner is hidden).
        let mut app = setup();
        app.screen = Rect::new(0, 0, 120, 30);
        app.window_focused = false;
        app.help_open = true;
        app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r6")));
        let (notices, ..) = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].body, "Incoming call");
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Incoming call from Bob in Beta")
        );
    }

    #[test]
    fn narrow_phone_call_banners_keep_buttons_clickable_and_viewport_aligned() {
        for width in [36u16, 40u16] {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_focus(Pane::Composer);
            app.rooms[0].call_participants = 2;

            let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
            redraw(&mut app, &mut terminal);
            let active_screen = screen_text(&terminal);
            assert!(
                active_screen.contains("Open call"),
                "width={width}: {active_screen}"
            );
            let open_rect = app
                .hits
                .rect_of(HitId::Do(Action::OpenCall))
                .expect("Open call clickable on phone");
            assert!(open_rect.width >= 9, "{open_rect:?}");

            app.ringing_call = Some(crate::matrix::RingingCall {
                room_id: "!other:example.org".into(),
                room_name: "Very Long Room Name".into(),
                caller: "Alice Longname".into(),
                event_id: "$ev:example.org".into(),
            });
            redraw(&mut app, &mut terminal);
            let ring_screen = screen_text(&terminal);
            assert!(
                ring_screen.contains("Open call"),
                "width={width}: {ring_screen}"
            );
            assert!(
                ring_screen.contains("Decline"),
                "width={width}: {ring_screen}"
            );
            let ring_open = app
                .hits
                .rect_of(HitId::Do(Action::OpenCall))
                .expect("Open call clickable when ringing on phone");
            let ring_decline = app
                .hits
                .rect_of(HitId::Do(Action::DeclineCall))
                .expect("Decline clickable when ringing on phone");
            assert!(ring_open.right() <= width, "{ring_open:?}");
            assert!(ring_decline.right() <= width, "{ring_decline:?}");
            assert_eq!(app.timeline.scroll, 0);
            let banner_y = ring_open.y;
            app.on_event(mouse(MouseEventKind::ScrollUp, 4, banner_y + 2));
            assert!(app.timeline.scroll > 0);
        }
    }

    #[test]
    fn previous_room_tracks_history_skips_left_reopens_closed_and_redacts_debug() {
        let mut app = App::demo();
        app.rooms = vec![
            Room::new("!alpha:example.org", "Alpha", RoomKind::Room),
            Room::new("!beta:example.org", "Beta", RoomKind::Room),
            Room::new("!gamma:example.org", "Gamma", RoomKind::Room),
        ];
        app.active = 0;

        // No previous room yet -> plain toast.
        app.perform(Action::LastRoom);
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("No previous room")
        );
        assert_eq!(app.open_index(), Some(0));

        // A -> B -> LastRoom -> A -> LastRoom -> B.
        app.show_room(1);
        assert_eq!(app.open_index(), Some(1));
        app.perform(Action::LastRoom);
        assert_eq!(app.open_index(), Some(0));
        // Also via Alt-P keybinding.
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::ALT,
        )));
        assert_eq!(app.open_index(), Some(1));

        // Debug redacts all room IDs in history.
        let dbg = format!("{app:?}");
        assert!(dbg.contains("room_history: 2"), "{dbg}");
        assert!(!dbg.contains("!alpha:example.org"), "{dbg}");
        assert!(!dbg.contains("!beta:example.org"), "{dbg}");

        // A -> B -> C, then B removed (left) -> LastRoom skips B and opens A.
        app.show_room(2);
        assert_eq!(app.open_index(), Some(2));
        app.rooms.remove(1);
        // `active` shifted from 2 to 1 after removing index 1.
        app.active = 1;
        app.perform(Action::LastRoom);
        assert_eq!(
            app.room().map(|r| r.id.as_str()),
            Some("!alpha:example.org")
        );

        // close_chat -> LastRoom reopens the closed room.
        app.perform(Action::CloseChat);
        assert!(app.chat_closed);
        assert_eq!(app.open_index(), None);
        app.perform(Action::LastRoom);
        assert!(!app.chat_closed);
        assert_eq!(
            app.room().map(|r| r.id.as_str()),
            Some("!alpha:example.org")
        );

        // reset_session clears room history.
        app.reset_session();
        assert!(app.room_history.is_empty());
        assert_eq!(app.last_room_index(), None);
    }

    #[test]
    fn previous_room_bounded_at_32_and_palette_reflects_has_last_room() {
        let mut app = App::demo();
        assert!(!app.palette_context().has_last_room);
        for i in 0..40 {
            app.record_room_history(format!("!r{i}:example.org"));
        }
        assert_eq!(app.room_history.len(), 32);
        assert_eq!(
            app.room_history.first().map(String::as_str),
            Some("!r8:example.org")
        );
        assert_eq!(
            app.room_history.last().map(String::as_str),
            Some("!r39:example.org")
        );

        // Palette entry disabled when no previous room, enabled once one exists.
        let pal_none = crate::palette::Palette::open(app.palette_context());
        let entry_none = pal_none
            .entries
            .iter()
            .find(|e| e.target == crate::palette::Target::Action(Action::LastRoom))
            .expect("LastRoom in palette");
        assert!(!entry_none.enabled);

        app.show_room(1);
        let pal_some = crate::palette::Palette::open(app.palette_context());
        let entry_some = pal_some
            .entries
            .iter()
            .find(|e| e.target == crate::palette::Target::Action(Action::LastRoom))
            .expect("LastRoom in palette");
        assert!(entry_some.enabled);
        assert_eq!(entry_some.hint.as_deref(), Some("Alt-P"));
    }

    #[test]
    fn browser_evicts_inactive_room_messages_beyond_lru_cap() {
        let mut app = App::demo();
        let (handle, _commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.platform = crate::platform::Platform::Browser;
        let msg = |i: usize| {
            vec![Message {
                id: format!("m{i}"),
                sender: "alice".to_owned(),
                body: format!("msg {i}"),
                ..Message::default()
            }]
        };
        app.rooms = (0..6)
            .map(|i| {
                Room::new(
                    &format!("!r{i}:example.org"),
                    &format!("R{i}"),
                    RoomKind::Room,
                )
            })
            .collect();
        app.active = 0;
        app.rooms[0].messages = msg(0);

        // Visit 0 -> 1 -> 2 -> 3 -> 4 -> 5 sequentially, populating each room's timeline
        // as it opens (matching real `MatrixEvent::Timeline` delivery).
        for idx in 1..6 {
            app.open_room(idx);
            app.rooms[idx].messages = msg(idx);
            if idx == 1 {
                // Give room 1 an active in-flight upload so it must be spared while sending.
                app.rooms[1].messages.push(Message {
                    id: "u1".to_owned(),
                    sender: "me".to_owned(),
                    state: SendState::Sending,
                    upload: Some((50, 100)),
                    ..Message::default()
                });
            }
        }

        // Open room (5) + two most recent (4, 3) stay populated; room 1 drops regular
        // messages and keeps ONLY its active upload message (`H3-5`); rooms 0 and 2 were
        // evicted and shrunk to capacity 0.
        assert!(app.rooms[0].messages.is_empty());
        assert_eq!(app.rooms[0].messages.capacity(), 0);
        assert_eq!(
            app.rooms[1]
                .messages
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["u1"]
        );
        assert!(app.rooms[2].messages.is_empty());
        assert_eq!(app.rooms[2].messages.capacity(), 0);
        assert!(!app.rooms[3].messages.is_empty());
        assert!(!app.rooms[4].messages.is_empty());
        assert!(!app.rooms[5].messages.is_empty());

        // `close_chat` runs eviction too (leaving 3 most recent in history populated).
        app.rooms[0].messages = msg(0);
        app.close_chat();
        assert!(app.rooms[0].messages.is_empty());
        assert!(!app.rooms[5].messages.is_empty());
        assert!(!app.rooms[4].messages.is_empty());
        assert!(!app.rooms[3].messages.is_empty());

        // Jumping to another room via `switch_room_state` also evicts past the cap.
        app.switch_room_state(0, true);
        app.rooms[0].messages = msg(0);
        // Active is 0, history tail is 5, 4, 3 -> keep {0, 5, 4}; room 3 gets evicted.
        assert!(!app.rooms[0].messages.is_empty());
        assert!(!app.rooms[5].messages.is_empty());
        assert!(!app.rooms[4].messages.is_empty());
        assert!(app.rooms[3].messages.is_empty());

        // Native terminals do NOT evict inactive room messages (`H3-6`).
        let mut native = App::demo();
        let (nh, _nc) = MatrixHandle::for_test();
        native.matrix = Some(nh);
        native.platform = crate::platform::Platform::Terminal;
        native.rooms = (0..8)
            .map(|i| {
                Room::new(
                    &format!("!n{i}:example.org"),
                    &format!("N{i}"),
                    RoomKind::Room,
                )
            })
            .collect();
        native.active = 0;
        native.rooms[0].messages = msg(0);
        for idx in 1..8 {
            native.open_room(idx);
            native.rooms[idx].messages = msg(idx);
        }
        for (idx, room) in native.rooms.iter().enumerate() {
            assert!(
                !room.messages.is_empty(),
                "terminal should retain cached room {idx}"
            );
        }

        // Demo mode (`matrix.is_none()`) never evicts inactive rooms.
        let mut demo = App::demo();
        demo.platform = crate::platform::Platform::Browser;
        let initial_non_empty: Vec<bool> =
            demo.rooms.iter().map(|r| !r.messages.is_empty()).collect();
        for idx in 0..demo.rooms.len() {
            demo.open_room(idx);
        }
        let after_non_empty: Vec<bool> =
            demo.rooms.iter().map(|r| !r.messages.is_empty()).collect();
        assert_eq!(initial_non_empty, after_non_empty);
    }

    #[test]
    fn jump_to_date_action_and_date_event_handling() {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            RoomSummary {
                id: "!a:example.org".into(),
                name: "Alpha".into(),
                category: crate::matrix::RoomCategory::Room,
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
                encrypted: false,
                call_participants: 0,
                lineage: Default::default(),
            },
            RoomSummary {
                id: "!inv:example.org".into(),
                name: "Invite".into(),
                category: crate::matrix::RoomCategory::Invite,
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
                encrypted: false,
                call_participants: 0,
                lineage: Default::default(),
            },
        ]));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a:example.org".into(),
            generation: app.generation,
            messages: vec![Message {
                id: "m1".into(),
                item: Some(ItemRef::Event("$ev1:example.org".into())),
                sender: "Alice".into(),
                body: "hello".into(),
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        });
        while commands.try_recv().is_ok() {}

        // Refuses while editing.
        app.compose_mode = ComposeMode::Edit(0);
        app.perform(Action::JumpToDate);
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Finish or cancel the edit first")
        );
        app.compose_mode = ComposeMode::Normal;

        // Refuses in an invite room (not joined).
        app.show_room(1);
        app.perform(Action::JumpToDate);
        assert_ne!(app.composer.text(), "/goto ");
        app.show_room(0);
        while commands.try_recv().is_ok() {}

        // Stashes non-empty non-slash draft + marks, sets `/goto `, Esc restores draft + marks.
        app.composer.set_text("hello Bob");
        app.complete.marks =
            vec![crate::complete::MentionMark::user("Bob", "@bob:example.org").with_at(Some(6))];
        app.set_focus(Pane::Timeline);
        app.perform(Action::JumpToDate);
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.composer.text(), "/goto ");
        assert!(app.complete.marks.is_empty());

        app.perform(Action::Back);
        assert_eq!(app.composer.text(), "hello Bob");
        assert_eq!(app.complete.marks.len(), 1);

        // Palette lists JumpToDate even unbound.
        let pal = crate::palette::Palette::open(app.palette_context());
        let jump_entry = pal
            .entries
            .iter()
            .find(|e| e.target == crate::palette::Target::Action(Action::JumpToDate))
            .expect("JumpToDate in palette");
        assert!(jump_entry.enabled);
        assert_eq!(jump_entry.title, "Jump to date");
        assert_eq!(jump_entry.hint, None);

        // Submit `/goto 2024-01-15`: sends EventByTimestamp, clears composer, restores draft.
        app.perform(Action::JumpToDate);
        app.composer.set_text("/goto 2024-01-15");
        app.perform(Action::Send);
        assert_eq!(app.composer.text(), "hello Bob");
        assert_eq!(app.complete.marks.len(), 1);
        let (req_id, sent_room) = match commands.try_recv() {
            Ok(MatrixCmd::EventByTimestamp {
                request, room_id, ..
            }) => (request, room_id),
            other => panic!("expected EventByTimestamp, got {other:?}"),
        };
        assert_eq!(sent_room, "!a:example.org");
        assert!(format!("{app:?}").contains("pending_date_jump: true"));

        // Stale request is ignored.
        app.on_matrix(MatrixEvent::DateEvent {
            request: req_id + 99,
            room_id: "!a:example.org".into(),
            result: Err(crate::matrix::DateJumpError::NotFound),
        });
        assert!(app.pending_date_jump.is_some());

        // Ok(event_id) jumps to the event (selects loaded event or sends OpenEvent).
        app.on_matrix(MatrixEvent::DateEvent {
            request: req_id,
            room_id: "!a:example.org".into(),
            result: Ok("$ev1:example.org".into()),
        });
        assert!(app.pending_date_jump.is_none());
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(0));

        // NotFound, Unsupported, and Failed toasts.
        app.pending_date_jump = Some((500, "!a:example.org".into()));
        app.on_matrix(MatrixEvent::DateEvent {
            request: 500,
            room_id: "!a:example.org".into(),
            result: Err(crate::matrix::DateJumpError::NotFound),
        });
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("No messages on or after that date")
        );

        app.pending_date_jump = Some((502, "!a:example.org".into()));
        app.on_matrix(MatrixEvent::DateEvent {
            request: 502,
            room_id: "!a:example.org".into(),
            result: Err(crate::matrix::DateJumpError::Unsupported),
        });
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Homeserver does not support jumping that far back by date")
        );

        app.pending_date_jump = Some((501, "!a:example.org".into()));
        app.on_matrix(MatrixEvent::DateEvent {
            request: 501,
            room_id: "!a:example.org".into(),
            result: Err(crate::matrix::DateJumpError::Failed),
        });
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Could not look up that date")
        );
    }

    #[test]
    fn input_scroll_moves_timeline_and_sidebar_one_to_one_while_mouse_wheel_stays_three() {
        let mut app = App::demo();
        // Lay out a desktop screen so hit rects for Sidebar and Timeline are populated.
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let tl_col = app.sidebar.width + 5;
        let sb_col = 2;
        let row = 5;
        assert_eq!(app.scroll_pane_key(sb_col, row), 1);
        assert_eq!(app.scroll_pane_key(tl_col, row), 2);

        // InputEvent::Scroll moves the timeline 1:1 (exact signed lines).
        app.timeline.scroll = 0;
        app.on_event(InputEvent::Scroll {
            column: tl_col,
            row,
            lines: -1,
        });
        assert_eq!(app.timeline.scroll, 1);
        app.on_event(InputEvent::Scroll {
            column: tl_col,
            row,
            lines: -5,
        });
        assert_eq!(app.timeline.scroll, 6);
        app.on_event(InputEvent::Scroll {
            column: tl_col,
            row,
            lines: 2,
        });
        assert_eq!(app.timeline.scroll, 4);

        // InputEvent::Scroll moves the sidebar 1:1 as well.
        app.sidebar.scroll = 0;
        app.on_event(InputEvent::Scroll {
            column: sb_col,
            row,
            lines: 3,
        });
        assert_eq!(app.sidebar.scroll, 3);
        app.on_event(InputEvent::Scroll {
            column: sb_col,
            row,
            lines: -1,
        });
        assert_eq!(app.sidebar.scroll, 2);

        // Native terminal MouseEventKind::ScrollUp still moves WHEEL_LINES (3).
        app.timeline.scroll = 0;
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: tl_col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.timeline.scroll, WHEEL_LINES);

        // Unified `scroll_at` scrolls popups (e.g. command palette) for both inputs.
        app.open_palette();
        let palette_scroll = |app: &App| -> usize {
            match &app.modal {
                Some(Modal::Palette(p)) => p.place.scroll,
                _ => panic!("expected Palette modal"),
            }
        };
        assert_eq!(palette_scroll(&app), 0);
        app.on_event(InputEvent::Scroll {
            column: tl_col,
            row,
            lines: 1,
        });
        assert_eq!(palette_scroll(&app), 1);
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: tl_col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(palette_scroll(&app), 3);
    }

    /// A4-4: When the worker restarts a session (emitting `Error` then a second
    /// `LoggedIn` + `Rooms`), `App` clears all in-flight request guards and modal busy
    /// flags, preserves composer drafts and open rooms, emits a fresh `OpenRoom` with a
    /// bumped generation, and re-issues active modal watches (`Manage`, `Devices`,
    /// `Keywords`, `Identity`).
    #[test]
    fn session_restart_clears_in_flight_guards_reopens_room_and_reissues_watches() {
        let (handle, mut cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            test_probes(),
            Some(handle),
            ColorScheme::Dark,
        );

        let room_summary = |id: &str, encrypted: bool| crate::matrix::RoomSummary {
            id: id.to_owned(),
            name: "Room A".to_owned(),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted,
            call_participants: 0,
            lineage: Default::default(),
        };

        // Initial login and open encrypted room `!a:x`.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![room_summary("!a:x", true)]));
        app.identity_watch();
        let gen_before = app.generation;

        // Type an unsent draft and wedge every in-flight guard + open a busy RoomInfo modal.
        app.composer.set_text("unsent draft text");
        app.saving.insert("file-key".to_owned());
        app.timeline.loading_older = true;
        app.timeline.loading_newer = true;
        app.pending_jump = Some(crate::app::global_search::PendingJump {
            room_id: "!a:x".to_owned(),
            event_id: "$e1".to_owned(),
            thread_root: None,
            generation: 99,
        });
        app.devices.recovery_request = Some(7);
        app.verify.setting_up = true;
        app.open_archive();
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.archive_runs(), "archive guard should be armed");
        assert!(app.reload_loses().archive);
        // Switch modal to a busy RoomInfo for `!a:x`.
        let mut info = crate::manage::InfoPopup::new("!a:x", "Room A", RoomKind::Room);
        info.busy = Some("Saving…");
        app.open_modal(Modal::RoomInfo(Box::new(info)));
        while cmds.try_recv().is_ok() {}

        // Session error followed by second LoggedIn + Rooms.
        app.on_matrix(MatrixEvent::Error("temporary failure".to_owned()));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![room_summary("!a:x", true)]));

        // Every in-flight guard cleared, draft preserved.
        assert!(app.saving.is_empty());
        assert!(!app.timeline.loading_older);
        assert!(!app.timeline.loading_newer);
        assert!(app.pending_jump.is_none());
        assert!(!app.archive_runs());
        assert!(app.devices.recovery_request.is_none());
        assert!(!app.verify.setting_up);
        assert_eq!(app.composer.text(), "unsent draft text");
        assert!(app.generation > gen_before);
        match &app.modal {
            Some(Modal::RoomInfo(popup)) => assert!(popup.busy.is_none()),
            other => panic!("expected RoomInfo modal preserved without busy, got {other:?}"),
        }

        let mut emitted = Vec::new();
        while let Ok(cmd) = cmds.try_recv() {
            emitted.push(cmd);
        }
        assert!(
            emitted.iter().any(|c| matches!(
                c,
                MatrixCmd::OpenRoom { room_id, generation }
                    if room_id == "!a:x" && *generation == app.generation
            )),
            "expected fresh OpenRoom for !a:x on restart: {emitted:?}"
        );
        assert!(
            emitted.iter().any(|c| matches!(
                c,
                MatrixCmd::Manage(crate::matrix::ManageCmd::Info { room_id }) if room_id == "!a:x"
            )),
            "expected ManageCmd::Info watch re-issued on restart: {emitted:?}"
        );
        assert!(
            emitted.iter().any(|c| matches!(
                c,
                MatrixCmd::Identity(crate::matrix::IdentityCmd::Watch(Some(w)))
                    if w.room_id == "!a:x"
            )),
            "expected IdentityCmd::Watch re-issued on restart: {emitted:?}"
        );

        // Also verify Devices and Keywords modal watches re-issue on restart.
        app.open_modal(Modal::Sessions(Box::default()));
        while cmds.try_recv().is_ok() {}
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut dev_cmds = Vec::new();
        while let Ok(cmd) = cmds.try_recv() {
            dev_cmds.push(cmd);
        }
        assert!(
            dev_cmds.iter().any(|c| matches!(
                c,
                MatrixCmd::Devices(crate::matrix::DevicesCmd::Watch(Some(_)))
            )),
            "expected DevicesCmd::Watch re-issued on restart: {dev_cmds:?}"
        );

        app.open_modal(Modal::Keywords(crate::keywords::KeywordsPopup::new(None)));
        while cmds.try_recv().is_ok() {}
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut kw_cmds = Vec::new();
        while let Ok(cmd) = cmds.try_recv() {
            kw_cmds.push(cmd);
        }
        assert!(
            kw_cmds.iter().any(|c| matches!(
                c,
                MatrixCmd::Keywords(crate::matrix::KeywordsCmd::Watch(Some(_)))
            )),
            "expected KeywordsCmd::Watch re-issued on restart: {kw_cmds:?}"
        );
    }
}

/// Pointer cursor hint for fine-pointer browser hover over `#term`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorHint {
    #[default]
    Default,
    Pointer,
    Text,
    ColResize,
}

/// Step specification for [`App::scroll_at`]: either a discrete terminal wheel notch
/// (using each target's default step) or an exact signed browser line count.
#[derive(Clone, Copy)]
enum ScrollAmount {
    Notch { up: bool },
    Lines(i16),
}

impl ScrollAmount {
    fn is_up(self) -> bool {
        match self {
            Self::Notch { up } => up,
            Self::Lines(lines) => lines < 0,
        }
    }

    fn delta(self, notch_step: isize) -> isize {
        match self {
            Self::Notch { up } => {
                if up {
                    -notch_step
                } else {
                    notch_step
                }
            }
            Self::Lines(lines) => isize::from(lines),
        }
    }

    fn abs_lines(self, notch_step: usize) -> usize {
        match self {
            Self::Notch { .. } => notch_step,
            Self::Lines(lines) => usize::from(lines.unsigned_abs()),
        }
    }
}
