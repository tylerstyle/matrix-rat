#![recursion_limit = "256"]
// A test may wait for what it tests; everywhere else `clippy.toml` refuses calls that
// block their thread unless the place says why it may.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
// Every match on one of our own enums names its variants, so adding one flags every
// place that must decide about it. Foreign enums (and tests) are exempt via `#[expect]`
// or the test-only allow below.
#![warn(clippy::wildcard_enum_match_arm)]
#![cfg_attr(test, allow(clippy::wildcard_enum_match_arm))]
// No `unwrap` or `expect` outside tests: what can fail is handled, and a place that
// cannot fail says why with `#[expect(clippy::expect_used, reason = "…")]`.
#![warn(clippy::unwrap_used, clippy::expect_used)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
// Public are only the names the command line uses (`cli`) and what a shell drives
// (`engine`); the documentation is read with `cargo doc --document-private-items`, where
// their links to the crate's own items lead somewhere, as they did when the binary was
// the crate.
#![allow(rustdoc::private_intra_doc_links)]
//! matrix-rat — a mouse-friendly Matrix client for the terminal: its engine.
//!
//! The client itself: the app, the Matrix worker, the terminal shell, `serve` and the
//! clients of its socket. The `matrix-rat` command (the package `matrix-rat` at the
//! workspace's root, its `src/main.rs`) reads the command line and calls what [`cli`]
//! makes public; a shell drives what [`engine`] makes public; every module stays the
//! crate's own.

mod action;
mod app;
mod archive;
mod audio;
mod catching;
mod catchup;
mod clipboard;
mod collect;
mod complete;
mod composer;
mod config;
mod crash;
mod dates;
mod details;
mod devices;
mod doctor;
mod editor;
mod emoji;
mod files;
mod format;
#[cfg(test)]
mod fuzz_regressions;
// The fuzzers' way in (the crate in fuzz/, outside the workspace, turns the feature on),
// and in tests the same checks replay what they found. Not part of what a shell uses.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub mod fuzzing;
mod gallery;
mod grant;
mod highlight;
mod identity;
mod images;
mod input;
mod keybar;
mod keymap;
mod keywords;
mod lineedit;
mod lists;
mod locks;
mod logsafe;
mod manage;
mod matrix;
#[cfg(test)]
mod measure;
mod menu;
mod modal;
mod model;
mod movie;
mod not_yet;
mod notes;
mod notify;
#[cfg(test)]
mod pages;
mod palette;
mod paths;
mod people;
mod person;
mod picture_metadata;
mod platform;
mod previews;
mod probes;
mod push;
mod qr_login;
mod recovery;
mod replaced;
mod reply_guard;
mod rich;
mod rowguard;
mod rt;
mod saved;
mod scroll;
mod shell;
#[cfg(test)]
mod sources;
mod storage;
#[cfg(all(test, not(target_family = "wasm")))]
mod testbus;
mod text;
mod textcmd;
mod theme;
mod time;
mod transcode;
mod ui;
mod upload;
mod verify;
mod video;
mod wakers;
mod way_out;
// The worker's scenarios, for a server test and for a real browser (web/check/scenarios.sh turns
// the feature on).
#[cfg(any(test, all(feature = "worker-scenarios", target_family = "wasm")))]
#[doc(hidden)]
pub mod worker_scenarios;

// The terminal's and the OS's alone: `serve` and its clients, the desktop's portal and
// window focus, the theme watch and the profile lock, the log file, the program's
// runtime and its memory pools. The browser build (`cargo check --lib --target
// wasm32-unknown-unknown`) leaves them out, together with the command line's [`cli`].
#[cfg(not(target_family = "wasm"))]
mod agent;
#[cfg(not(target_family = "wasm"))]
mod child;
#[cfg(not(target_family = "wasm"))]
mod focus;
#[cfg(not(target_family = "wasm"))]
mod heap;
#[cfg(not(target_family = "wasm"))]
mod lock;
#[cfg(not(target_family = "wasm"))]
mod logging;
#[cfg(not(target_family = "wasm"))]
mod portal;
#[cfg(not(target_family = "wasm"))]
mod runtime;
#[cfg(not(target_family = "wasm"))]
mod user_fs;
#[cfg(not(target_family = "wasm"))]
mod watch;

/// What a shell outside this crate drives (the web app's shell); the terminal
/// shell inside the crate (`shell::terminal`) uses the same items. The app is made with
/// [`App::new_in_scheme`](engine::App::new_in_scheme) from a [`Config`](engine::Config),
/// a [`Storage`](engine::Storage) of the shell's, the [`Probes`](engine::Probes) (in
/// the browser [`NothingHere`](engine::NothingHere): nothing there to run) and the
/// Matrix worker; the shell sets what it decides at start (such as its
/// [`Platform`](engine::Platform)), hands the app its input and
/// the worker's events, draws it with [`draw`](engine::draw), and carries out what it
/// asks: [`OsRequest`](engine::OsRequest)s, the notices
/// ([`ReadyNotices`](engine::ReadyNotices)), the window title, the text to copy. A shell
/// with a text field of its own mirrors [`App::text_focus`](engine::App::text_focus) in
/// it and hands back what is typed there as [`InputEvent::Edit`](engine::InputEvent::Edit).
/// `App`'s `pub` methods are exactly that; what only the terminal can carry out
/// (players, recorders, programs, the editor, the clipboard's tools, the pictures'
/// escape codes) stays the crate's.
pub mod engine {
    pub use crate::app::{
        App, BrowserDraftLine, BrowserEmojiEntry, BrowserEmojiSection, BrowserEmojiState,
        BrowserQuickReact, CursorHint, EnterHint, FilePlace, LineKind, OsRequest, ReadyNotices,
        ReloadLoses, SecretKind, SelectedText, TextFocus, TextKind, TextPlace, Touch, Touched,
        UpdateBanner,
    };
    pub use crate::emoji::{EmojiCategory, SkinTone};
    // The browser's page plays sounds itself: what it is asked (`OsRequest::PlayAudio`,
    // `OsRequest::AudioControl`), what it can play, and what it answers (`App::on_audio`).
    pub use crate::audio::{
        Control as AudioControl, End as AudioEnd, Format as AudioFormat, Formats as AudioFormats,
        MAX_AMPLITUDE, MAX_DURATION as MAX_MEDIA_DURATION, PlaybackSpeed, PlayerEvent,
        PlayerUpdate, Reported as AudioReported, SEEK_SECONDS,
    };
    // Opt-in browser voice recording (MediaRecorder WebM/Opus -> Ogg/Opus remux).
    pub use crate::audio::record::{
        BROWSER_LONGEST, BROWSER_MAX_BYTES, BROWSER_STOP_FALLBACK_MS, BROWSER_WARN_BEFORE,
        Failure as RecordFailure, LimitStatus as RecordLimitStatus, Limits as RecordLimits,
        QUIET as RECORD_QUIET, RecordControl, RecordEvent, RecordUpdate, Recording, WAVE_VALUES,
        build_waveform as build_voice_waveform, is_ogg_opus, limit_status as record_limit_status,
        scaled as scale_voice_level,
    };
    pub use crate::audio::webm_opus::{
        RemuxError, Remuxed, WebmOpusStream, remux_bounded as remux_webm_opus,
        remux_salvage_bounded as remux_webm_opus_salvage,
    };
    pub use crate::composer::floor_grapheme;
    pub use crate::config::Config;
    pub mod crash {
        pub use crate::crash::{
            BROWSER_HINT, BROWSER_UNSAVED_HINT, BuildInfo, CRASH_LOOP_KEY, CRASH_LOOP_MAX_ENTRIES,
            CRASH_LOOP_STALE_SECS, CRASH_LOOP_THRESHOLD, CRASH_LOOP_WINDOW_SECS, CrashNote,
            CrashPart, MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES, MAX_WHERE_LEN, NOTE_HEADER,
            RAW_PANIC_ENV, RESET_EVENT_CACHE_KEY, STORAGE_KEY, TERMINAL_HINT, catch_unwind_future,
            catch_unwind_sync, format_note, format_note_with_where, is_rapid_crash_loop,
            is_recent_crash_loop_entry, now_utc_secs, place, record_crash_loop,
        };
        #[cfg(not(target_family = "wasm"))]
        pub use crate::crash::{
            read_note_file, record_worker_panic, record_worker_panic_for, remove_note_file,
            scope_survivable_task, supervise_worker_task,
        };
    }
    pub use crate::doctor::StorageEstimate;
    pub use crate::highlight::{MAX_SYNTAX_PACK_BYTES, SyntaxPackError, install_syntaxes};
    // The browser's page plays videos in an overlay of its own: what it is asked
    // (`OsRequest::UnlockVideo`, `OsRequest::PlayVideo`, `OsRequest::CloseVideo`,
    // `OsRequest::ReleaseVideo`), what it can play, and what it answers (`App::on_video`).
    pub use crate::video::{
        DESKTOP_MAX_FILE as VIDEO_DESKTOP_MAX_FILE, Event as VideoEvent, Format as VideoFormat,
        Formats as VideoFormats, Overlay as VideoOverlay, PHONE_MAX_FILE as VIDEO_PHONE_MAX_FILE,
        Phase as VideoPhase, Update as VideoUpdate, max_file as video_max_file,
    };
    // Files the shell was given (the browser's picker, a paste, a drop), for
    // `App::on_files_for`; the browser reads none larger than it sends (`App::send_limit`),
    // and none whole larger than `BIG_FILE` (the page holds those: `PickedFile`).
    pub use crate::files::{
        BIG_FILE, BROWSER_SEND_LIMIT, BrowserThumbnail, LARGE_FILE, Picked, PickedFile, Source,
        VideoMeta, browser_download_limit,
    };
    // What `OsRequest::Download` and `OsRequest::PlayVideo` bring: bytes, or a file that a
    // `Blob` of the page holds, which it lets go of when a login ends or the page stops.
    #[cfg(target_family = "wasm")]
    pub use crate::files::let_go_of_held_downloads;
    pub use crate::files::{Content, HeldDownload};
    #[cfg(feature = "bench-pictures")]
    pub use crate::images::bench as bench_pictures;
    pub use crate::images::{
        AvatarKind, AvatarPlacement, AvatarScaleError, BlurHash, BrowserImageHeader,
        MAX_DECODE_SIDE, PictureKind, PicturePlacement, check_browser_bitmap_header, fit_within,
    };
    pub use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MediaKeyCode, ModifierKeyCode,
        MouseButton, MouseEvent, MouseEventKind, ShellCommand,
    };
    pub use crate::keybar::{BarKey, LatchState, ModifierLatch};
    pub use crate::matrix::{
        MatrixEvent, MatrixHandle, Notice, SecretStoreMode, SyncStatus, WorkerOptions, spawn_with,
    };
    pub use crate::shell::event_batch::{BatchLimits, EventBatch, WorkerStop};
    pub use crate::shell::held_events::HeldEvents;
    pub use crate::upload::{
        MAX_VIDEO_THUMBNAIL_BYTES, SmallVersionBox, SmallVersionProbe,
        THUMBNAIL as UPLOAD_THUMBNAIL, probe_small_version_box, small_version_box,
    };
    // The browser's session: the account service's answer, at the page's start, and the
    // single-tab browser write/panic fences.
    #[cfg(target_family = "wasm")]
    pub use crate::matrix::{
        abandon_browser_on_panic, browser_login_offered, hand_over_oauth_answer, has_active_worker,
        is_browser_write_fenced, is_oauth_answer, set_browser_write_fenced,
    };
    pub use crate::notify::{
        DueReminder, NotificationFailure, NotificationPermission, NotifyIcon, NotifyMode,
        reminder_title_and_text, title_and_text,
    };
    pub use crate::paths::Paths;
    pub use crate::platform::Platform;
    pub use crate::probes::{NothingHere, Probes};
    // What the browser's shell needs for pushes while the app is closed.
    pub use crate::push::{
        SubscribeFailure as PushSubscribeFailure, Subscription as PushSubscription,
        Support as PushSupport,
    };
    // The app's clock, and the timers its shell waits with: a tick for
    // `App::on_tick`, the searches that wait for a pause in typing (`App::search_deadline`),
    // and bounded waits such as service worker readiness.
    #[cfg(target_family = "wasm")]
    pub use crate::rt::yield_turn;
    pub use crate::rt::{MissedTickBehavior, interval, sleep_until, timeout};
    pub use crate::storage::{Aside, DRAFTS_LEFT_KEY, Key, Listing, Removal, Storage};
    pub use crate::text::width as display_width;
    pub use crate::theme::{ColorScheme, PageColors};
    pub use crate::time::Instant;
    pub use crate::ui::{BackdropRect, JumboPlacement, draw};
    // What the app hands over that may be secret (a recovery key it copies or
    // downloads): wiped from memory when the shell drops it.
    pub use zeroize::Zeroizing;
}

/// What the command line (the package `matrix-rat`'s `src/main.rs`) uses, under the paths
/// it has inside the crate, and nothing else of those modules.
#[cfg(not(target_family = "wasm"))]
pub mod cli {
    pub mod agent {
        pub mod client {
            pub use crate::agent::client::{
                ClientError, Sender, With, check_caption_arg, check_event_arg, check_from_args,
                check_reply_arg, check_room_arg, download, exit, file_arg, folder_arg, listen,
                read, rooms, send, send_file, send_folders_arg, text_arg,
            };
        }
        pub mod mcp {
            pub use crate::agent::mcp::{Config, MAX_AGENT_NAME, NAME_ENV, agent_name, run_stdio};
        }
        pub mod proto {
            pub use crate::agent::proto::Trust;
        }
        pub mod serve {
            pub use crate::agent::serve::{
                EXIT_NEED_LOGIN, EXIT_TEMPORARY, NeedLogin, exit_code, run,
            };
        }
    }
    pub mod config {
        pub use crate::config::Config;
    }
    pub mod crash {
        pub use crate::crash::{CrashPart, install_panic_hook, set_note_path, set_part};
    }
    pub mod doctor {
        pub use crate::doctor::command_line;
    }
    pub mod files {
        pub use crate::files::remove_active_partials_bounded;
    }
    pub mod heap {
        pub use crate::heap::limit_pools;
    }
    pub mod lock {
        pub use crate::lock::ProfileLock;
    }
    pub mod logging {
        pub use crate::logging::{init, init_stderr};
    }
    pub mod logsafe {
        pub use crate::logsafe::kind_any;
    }
    pub mod notify {
        pub use crate::notify::set_app_icon;
    }
    pub mod paths {
        pub use crate::paths::Paths;
    }
    pub mod push {
        pub use crate::push::gateway::{Config, keygen, keygen_hint, public_key, run};
    }
    pub mod runtime {
        pub use crate::runtime::build_runtime;
    }
    pub mod shell {
        pub mod terminal {
            pub use crate::shell::terminal::run;
        }
    }
    pub mod theme {
        pub use crate::theme::TEMPLATES;
    }
    pub mod watch {
        pub use crate::watch::{ignore_reload_signal, signal_running_instances};
    }
}
