//! The app: everything that is on the screen and everything the user does, whether it runs in a
//! terminal or in a browser's page.
//!
//! [`App`] holds all of its state, in one struct. One thread works on it: a shell around it
//! (`crate::shell`, or the page in `web/`) hands over what comes in, one thing after the other, and
//! has `crate::ui` draw the result. So nothing in here may wait. The Matrix library is never called
//! from here: what is wanted of it is told to the worker ([`App::send_matrix`]), which answers with
//! events. What is wanted of the machine is asked of the shell, which comes for it (`os_request.rs`,
//! and the functions named `take_…`).
//!
//! A new field of [`App`] gets its first value in `start.rs` and its line in `reset.rs`, which says
//! whether it goes with the session. A test wants it named in `fresh/fields.rs`, too.
//!
//! `App` is a long list of fields, but each file below has only its own subject, with functions of
//! `App` for it and often a type of its own for its state:
//!
//! - **What comes in:** keys and pasted text in `input.rs`, clicks and the wheel in `mouse.rs`, the
//!   worker's news in `matrix_events.rs`, passing time in `ticks.rs`, another time zone in
//!   `time_zone.rs`, everything else from the shell in `shell_hooks.rs`.
//! - **What is done:** `perform.rs` carries out every [`Action`](crate::action::Action), whether a
//!   key, a click, a menu or the palette asked for it.
//! - **From the start to the end:** `start.rs`, `login.rs`, `qr_login.rs`, `first_room.rs`,
//!   `logout.rs`, `reset.rs`, `ended.rs`, `waited.rs`, `quitting.rs`; a crash of the worker in
//!   `worker_restart.rs` and `unsure.rs`; the note that a crash leaves behind in `crash.rs`.
//! - **The room list:** `sidebar.rs`, `rooms_bar.rs`, `spaces.rs`, `unread.rs`, `replaced.rs`;
//!   which chat is open in `open_room.rs`.
//! - **The messages:** `timeline.rs`, `thread.rs`, `message_actions.rs`, `search.rs`, `links.rs`,
//!   `previews.rs`, `code.rs`, `code_colours.rs`, `calls.rs`; pictures, sound and video in
//!   `media.rs`, `playback.rs`, `video.rs`, `files.rs`, `notes.rs`.
//! - **The message box:** `composer.rs`, `complete.rs`, `commands.rs`, `external_editor.rs`,
//!   `drafts.rs`; what is sent with a message in `attach.rs`, `picked.rs`, `paste_picture.rs`,
//!   `transcode.rs`, `typed_paths.rs`, `voice.rs`.
//! - **On its way to the server:** `sends_wait.rs`, `edits_out.rs`, `direct_retry.rs`,
//!   `big_upload.rs`, `queued.rs`, `queue_waits.rs`.
//! - **Windows:** `popups.rs` opens and closes them, `lists.rs` moves in their lists. For what
//!   each is about: `palette.rs`, `menu.rs`, `settings.rs`, `themes.rs`, `keybinds.rs`, `rooms.rs`,
//!   `moderation.rs`, `people.rs`, `person.rs`, `safety.rs`, `devices.rs`, `verify.rs`,
//!   `recovery.rs`, `grant.rs`, `catching.rs`, `identity.rs`, `keywords.rs`, `saved.rs`,
//!   `thread_list.rs`, `gallery.rs`, `global_search.rs`, `search_deadlines.rs`, `collect.rs`,
//!   `poll.rs`, `emoji_picker.rs`, `emoji_browser.rs`, `emotes.rs`, `details.rs`, `doctor.rs`,
//!   `begun.rs`.
//! - **That a key or a click does what the user meant:** `drawn.rs`, `rows_seen.rs`, `rowguard.rs`,
//!   `typed.rs`, `held.rs`, `once.rs`, `twice.rs`, `finger.rs`, `clicked.rs`; what must be
//!   pressed twice in `question.rs`.
//! - **What is told beside the chat:** `status.rs`, `notices.rs`, `title.rs`, `push.rs`.
//! - **What is asked of the shell:** `os_request.rs`, `fs_query.rs`; for the browser's page
//!   `page_pictures.rs`, `text_field.rs`, `selected.rs`.
//! - **For tests and fuzzers:** `inventory.rs`, `random.rs`, `samples.rs`, `fresh.rs`,
//!   `late_news.rs`, `needs.rs`, `decided.rs`, `again.rs`, `kept_rows.rs`, `stored_screens.rs`,
//!   `platform.rs`, `measure.rs`.

#[cfg(all(test, not(target_family = "wasm")))]
mod again;
mod attach;
mod begun;
mod big_upload;
mod calls;
mod catching;
mod clicked;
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
pub(crate) mod inventory;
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
mod meant;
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
mod perform;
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
mod reset;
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
mod start;
mod status;
#[cfg(test)]
mod stored_screens;
mod text_field;
mod themes;
mod thread;
mod thread_list;
mod ticks;
mod time_zone;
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
pub use finger::{Touch, Touched};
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
pub(crate) use worker_restart::{NOT_CONNECTED, NOT_CONNECTED_NOTICE, WorkerState};

use std::path::PathBuf;
use std::time::Duration;

use ratatui::layout::Rect;

use crate::action::Pane;
use crate::composer::Composer;
use crate::input::{KeyCode, KeyModifiers};
use crate::keymap::Keymap;
use crate::matrix::{MatrixCmd, MatrixHandle, SyncStatus};
use crate::modal::Modal;
use crate::model::{Message, Room};
use crate::probes::Probes;
use crate::scroll::controls::Controls;
use crate::storage::Storage;
use crate::theme::{ColorScheme, Theme};
use crate::time::Instant;
use crate::ui::hit::HitMap;
use input::KeyFrom;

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
    /// `true` when a live worker crashes or restarts.
    is_demo: bool,
    /// True while the worker is in `run_active_session`'s 5-second error retry backoff.
    session_restarting: bool,
    /// The worker's session unwinds from a panic (`MatrixEvent::WorkerCrashing`): the
    /// answers that sends were not sent are left to the crash's rescue, which gives all
    /// back at once, until the crash is told.
    worker_crashing: bool,
    /// What the crashing worker was sending, and of which it is not known whether it went.
    crash_unsure: Vec<&'static str>,
    /// What went out past the send queue and may be at the server although it failed.
    direct_retries: direct_retry::DirectRetries,
    /// Current lifecycle state of the background Matrix worker.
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
    touched: Option<finger::Touch>,
    /// What the open window asks to be pressed again (see `question`).
    asking: question::Asking,
    /// Which fields and buttons of the open window have a row, where not all of them have.
    pub(crate) controls: Controls,
    /// Bounded queue of `(request_id, active text target)` pairs recorded when async
    /// `OsRequest::ReadClipboard { id }` calls were issued, so late or out-of-order
    /// clipboard reads are matched by ID, never mis-paired after a dropped/hung read,
    /// and cleared when the asking modal closes or the user logs out.
    pending_pastes: std::collections::VecDeque<(u64, text_field::PasteTarget)>,
    next_paste_id: u64,
    pub(crate) rooms: Vec<Room>,
    pub(crate) active: usize,
    pub(crate) focus: Pane,
    /// The user writes in the message box (`text_field/writing.rs`).
    writing: bool,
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
    /// The user's time zone, as the times of the messages were last written in (`time_zone.rs`).
    time_zone: crate::time::Offsets,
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
    /// Which timeline the open conversation's messages have their ids of (`Message::id`): another
    /// number with each one that was shown. In two timelines an id may mean two messages.
    ids_of: u64,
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
    /// set-aside or half-written siblings immediately, and the browser's what a page left.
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
            .field("controls", &self.controls)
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
            .field("ids_of", &self.ids_of)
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

    pub(crate) fn room_id(&self) -> Option<String> {
        self.room().map(|room| room.id.clone())
    }

    fn send_matrix(&self, command: MatrixCmd) {
        if let Some(matrix) = &self.matrix {
            matrix.send(self.in_thread(command));
        }
    }
}

#[cfg(test)]
mod tests;
