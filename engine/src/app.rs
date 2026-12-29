//! Application state and input handling. The event loop is the shell's (`shell::terminal`).

#[cfg(all(test, not(target_family = "wasm")))]
mod again;
mod attach;
mod begun;
mod big_upload;
mod calls;
mod catching;
mod code;
mod code_colours;
pub mod collect;
mod commands;
mod complete;
mod composer;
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
mod links;
mod lists;
mod logout;
#[cfg(test)]
mod measure;
mod media;
mod menu;
mod message_actions;
mod moderation;
mod notes;
mod notices;
mod once;
mod open_room;
mod os_request;
mod page_pictures;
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
mod settings;
mod shell_hooks;
mod sidebar;
mod spaces;
mod status;
mod text_field;
mod themes;
mod thread;
mod thread_list;
mod timeline;
mod title;
mod transcode;
mod twice;
mod typed;
mod typed_paths;
mod unread;
mod unsure;
mod verify;
mod video;
mod voice;
mod waited;
mod worker_restart;

pub(crate) use attach::Scope;
pub use attach::{AttachState, ReloadLoses};
pub use composer::{ComposeMode, ComposerView};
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
pub(crate) use logout::LOGOUT_CAUGHT;
pub(crate) use media::ViewerNav;
#[cfg(not(target_family = "wasm"))]
pub use notes::WavRequest;
pub use notices::ReadyNotices;
pub use open_room::RoomTest;
pub use os_request::OsRequest;
pub use picked::FilePlace;
pub use playback::{AudioState, AudioView};
pub use selected::SelectedText;
pub(super) use shell_hooks::MAX_PENDING_PASTES;
pub use sidebar::{SideRow, SidebarState};
pub use status::UpdateBanner;
pub(crate) use status::UploadBar;
pub use text_field::{EnterHint, LineKind, SecretKind, TextFocus, TextKind, TextPlace};
pub use timeline::TimelineState;
pub use transcode::ConvertView;
pub(super) use typed_paths::{
    format_completion_options, validate_avatar_path_with_hooks, validate_avatar_source,
};
pub use voice::{RecordingView, TakePhase};
pub(crate) use worker_restart::WorkerState;

use std::path::PathBuf;
use std::time::Duration;

use ratatui::layout::Rect;

use crate::action::{Action, Dir, Pane};
use crate::composer::Composer;
use crate::config::Config;
use crate::identity::Warning;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crate::keymap::{self, Context, Keymap};
use crate::lineedit::{EditKeys, EditOutcome, LineEdit};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, Recovered, RecoveryStatus, SyncStatus};
use crate::modal::{
    EmojiPicker, LoginForm, Modal, Pick, ReportForm, Setting, SettingKind, SettingsMenu,
};
use crate::model::{Message, MsgKind, Room, RoomKind, SendState, demo_rooms};
use crate::probes::Probes;
use crate::storage::Storage;
use crate::theme::{ColorScheme, DEFAULT_THEME, Theme};
use crate::time::Instant;
use crate::ui::hit::{Button, HitId, HitMap, InputTarget};
use crate::ui::{SIDEBAR_MIN, max_sidebar};
use notices::COUNT_NOTICE_WAIT;
use question::{About, By, Pressed};
use status::{SESSION_UNSAVED_LONG, TOAST_LONG_TIME, TOAST_SHORT, TOAST_TIME};
use themes::desired_theme_for;
use timeline::{MAX_EMPTY_FORWARD, older_retry_pause};

const WHEEL_LINES: usize = 3;

/// Where a key came from, for the one step that tells them apart (`App::on_key_from`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyFrom {
    /// A keyboard, or a key the shell passes on as one.
    Keys,
    /// The key bar's `↵` with no `Ctrl` or `Alt` on
    /// ([`crate::input::ShellCommand::Enter`]).
    BarEnter,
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

    pub(crate) fn messages(&self) -> &[Message] {
        self.room().map_or(&[], |room| room.messages.as_slice())
    }

    fn messages_mut(&mut self) -> Option<&mut Vec<Message>> {
        self.timeline_rev += 1;
        let open = self.open_index()?;
        self.rooms.get_mut(open).map(|room| &mut room.messages)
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

    /// Whether the session has ended (logged out or waiting on the login/reauth form).
    pub fn is_logged_out(&self) -> bool {
        self.logged_out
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

    pub(crate) fn room_id(&self) -> Option<String> {
        self.room().map(|room| room.id.clone())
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

/// Away from the terminal window this long, the sync is seen to when it comes back
/// (`MatrixCmd::NudgeSyncAfterFocus`: started again if no answer came for longer than a
/// long poll).
const AWAY_NUDGE: Duration = Duration::from_secs(30);
/// Ticks come four times a second; one that comes this much later, by either clock,
/// follows a sleep of the machine or a stop of the app.
const CLOCK_JUMP: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests;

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
