//! Application state: `App` with all its fields, how it begins, what the end of a session clears,
//! and `App::perform`, which carries out an action. The rest is in `app/`, one file for each subject:
//! keys come in at `input.rs`, clicks at `mouse.rs`, the worker's news at `matrix_events.rs`. The
//! event loop is the shell's (`shell::terminal`).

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
#[cfg(test)]
mod decided;
mod details;
mod devices;
mod direct_retry;
mod doctor;
mod drafts;
mod drawn;
mod edits_out;
mod emoji_browser;
mod emoji_picker;
mod emotes;
mod ended;
mod external_editor;
mod files;
mod finger;
mod first_room;
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) mod fresh;
mod fs_query;
mod gallery;
pub mod global_search;
pub(crate) mod grant;
mod held;
mod identity;
mod input;
#[cfg(any(test, feature = "fuzzing"))]
mod inventory;
#[cfg(test)]
mod kept_rows;
mod keybinds;
mod keywords;
#[cfg(test)]
mod late_news;
mod links;
mod lists;
mod login;
mod logout;
mod matrix_events;
#[cfg(test)]
mod measure;
mod media;
mod menu;
mod message_actions;
mod moderation;
mod mouse;
#[cfg(test)]
mod needs;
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
mod popups;
mod previews;
mod push;
mod qr_login;
pub(crate) mod question;
mod queue_waits;
mod queued;
mod quitting;
#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
pub(crate) mod random;
mod recovery;
mod replaced;
mod rooms;
mod rooms_bar;
mod rowguard;
mod rows_seen;
mod safety;
#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
mod samples;
mod saved;
pub mod search;
mod search_deadlines;
mod selected;
mod sends_wait;
mod settings;
mod shell_hooks;
mod sidebar;
mod spaces;
mod status;
#[cfg(test)]
mod stored_screens;
mod text_field;
mod themes;
mod thread;
mod thread_list;
mod ticks;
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
pub use finger::Touched;
#[cfg(not(target_family = "wasm"))]
pub(crate) use fs_query::AVATAR_PREPARE_TIMEOUT;
#[cfg(not(target_family = "wasm"))]
pub use fs_query::{FsKindKey, FsQuery, FsReply};
pub(crate) use logout::LOGOUT_CAUGHT;
pub(crate) use media::ViewerNav;
pub use mouse::CursorHint;
#[cfg(not(target_family = "wasm"))]
pub use notes::WavRequest;
pub use notices::ReadyNotices;
pub use open_room::RoomTest;
pub use os_request::OsRequest;
pub use picked::FilePlace;
pub use playback::{AudioState, AudioView};
pub(super) use popups::{bump_search_gen, search_debounce_deadline, take_due_search_debounce};
pub use selected::SelectedText;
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
use crate::input::{KeyCode, KeyModifiers};
use crate::keymap::{self, Keymap};
use crate::matrix::{MatrixCmd, MatrixHandle, SyncStatus};
use crate::modal::{EmojiPicker, Modal, SettingsMenu};
use crate::model::{Message, MsgKind, Room, RoomKind, SendState, demo_rooms};
use crate::probes::Probes;
use crate::storage::Storage;
use crate::theme::{ColorScheme, DEFAULT_THEME, Theme};
use crate::time::Instant;
use crate::ui::hit::HitMap;
use input::KeyFrom;
use themes::desired_theme_for;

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
    /// the status line until a save works
    /// ([`MatrixEvent::SessionSaved`](crate::matrix::MatrixEvent::SessionSaved)).
    pub(crate) session_unsaved: bool,
    /// How many stores set aside at earlier logins of this account are kept here: a
    /// logout deletes them, and its confirmation says so
    /// ([`MatrixEvent::EarlierStores`](crate::matrix::MatrixEvent::EarlierStores)).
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
    /// Which entries stand in the rows of the last frame (see `rows_seen`).
    rows_seen: rows_seen::RowsSeen,
    /// What the finger came down on whose touch is handled as a click now (see `finger`).
    touched: Option<finger::Touched>,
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
    /// [`TOAST_LONG_TIME`](status::TOAST_LONG_TIME).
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
    /// What went with an earlier session, and is not told yet.
    pub(crate) ended: ended::Ended,
    /// What the user was asked before quitting.
    pub(crate) quitting: quitting::Quitting,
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
            .field("ended", &self.ended)
            .field("quitting", &self.quitting)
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
            rows_seen: rows_seen::RowsSeen::default(),
            touched: None,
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
            ended: Default::default(),
            quitting: Default::default(),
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
            quitting,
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
            rows_seen,
            touched,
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
            explicit_logout: _,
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
            ended,
        } = self;
        // What ran of them was stopped above.
        audio.reset_session();
        video.reset_session();
        rooms.clear();
        // They stand for the rooms and messages by their positions (see `drawn`).
        hits.clear();
        *rows_seen = Default::default();
        *touched = None;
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
        *edits = Default::default();
        // (What went with this session stays, for the next login of its account to tell. A logout
        // empties it: `Self::forget_what_ended`.)
        ended.reset_session();
        // (It was asked about things of the session that ends.)
        *quitting = Default::default();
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
        self.carry_out(action);
    }

    /// What the action does. Whether it is offered here, and whether it needs a chat that is not
    /// open, was asked before ([`Self::perform`]).
    fn carry_out(&mut self, action: Action) {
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
            Action::GoToNotSent => self.go_to_not_sent(),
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

    fn send_matrix(&self, command: MatrixCmd) {
        if let Some(matrix) = &self.matrix {
            matrix.send(self.in_thread(command));
        }
    }
}

#[cfg(test)]
mod tests;
