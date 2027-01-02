//! The loop: one thread, no runtime of our own (docs/developers/WEB-PHASE-2.md §2, "The loop").
//!
//! [`Shell`] holds the app and the grid. Each thing that happens (a key, a click, the
//! tick, a search timer, the colour scheme) is a [`Work`], handed to [`Shell::run`] by
//! the DOM listener or task that got it, and handled at once, in that listener: what the
//! browser allows only inside the user's gesture (opening a link, writing the clipboard)
//! is done there. `App` is borrowed for the work, the effects are taken out, and they are
//! carried out after the borrow ends: some DOM calls fire events at once, whose listener
//! then finds the shell busy, queues its work and returns, and the handler under way
//! does it before it returns. Nothing is borrowed across an `.await`
//! (`clippy::await_holding_refcell_ref`).
//!
//! Drawing: never ratzilla's `draw_web` (a frame on every animation frame). When the app
//! says something changed (`take_dirty`), or the window was resized, the shell asks for
//! one animation frame and draws there; a new size goes to the app as `Resize` before
//! that draw, so nothing is drawn once at the old size.
//!
//! Here is what must stand together: the queue, the frame, the draw, and carrying out what the
//! app asks for. What a single kind of work needs is in the files of `shell/`.

mod grid;
mod input;
mod notifications;
mod overlays;
mod pictures;
mod session;
mod start;
mod window;

use crate::bar_hold::BarHold;
use crate::drafts_left::DraftsLeft;
use crate::field::{self, GestureFocus};
use crate::keybar::{KeyBarMode, ModifierLatch};
use crate::notify::{DeliveryState, NoticeClick};
use crate::storage::LocalStore;
use crate::{
    audio_dom, avatars_dom, back, backdrop_dom, bitmaps, dom, emoji_dom, field_dom, files_dom,
    jumbo_dom, listen, notify_dom, page, pictures_dom, pointer, push_dom, service_worker,
    video_dom, voice_dom,
};
use grid::{DefaultCellColors, GridBackend};
use matrix_rat_engine::engine::{
    App, AudioEnd, BROWSER_SEND_LIMIT, ColorScheme, CursorHint, EmojiCategory, EventBatch,
    FilePlace, HeldEvents, InputEvent, Instant, KeyEventKind, MatrixEvent, MatrixHandle,
    MissedTickBehavior, MouseEvent, NotificationFailure, NotificationPermission, OsRequest, Picked,
    PictureKind, PlayerEvent, PlayerUpdate, PushSubscribeFailure, PushSubscription, ReadyNotices,
    RecordUpdate, ShellCommand, StorageEstimate, SyncStatus, Touch, UpdateBanner, VideoEvent,
    VideoUpdate, WorkerStop, Zeroizing, draw, interval, sleep_until,
};
use ratzilla::ratatui::Terminal;
use ratzilla::ratatui::layout::Size;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::Element;

/// The module stopped: a panic ran its hook (the module runs no more after it, but a
/// listener of the page may still call in). Nothing is done after it.
pub(crate) static STOPPED: AtomicBool = AtomicBool::new(false);

/// Something that happened, for the app.
pub(crate) enum Work {
    Input(InputEvent),
    /// The click that a touch became, with how that touch began, if that is known.
    Touch(MouseEvent, Option<Touch>),
    /// Mirrors a non-collapsed DOM selection (or clears it) in the focused composer.
    ComposerSelection(Option<(usize, usize)>),
    /// The shell's native text control lost DOM focus: clear active room-filter focus
    /// without marking the app dirty or forcing a DOM write.
    ClearRoomFilterActive,
    /// The 250 ms beat: `App::on_tick`.
    Tick,
    /// A search's debounce deadline may have come.
    Deadlines,
    /// The system's colour scheme changed.
    Scheme(ColorScheme),
    /// The system's `prefers-reduced-motion: reduce` setting changed.
    ReducedMotion(bool),
    /// Files from the picker, a paste or a drop: `App::on_files_for`.
    Files(FilePlace, Vec<Picked>),
    /// Count of queued and in-flight picked/pasted/dropped files being read.
    ReadingFiles(usize),
    /// A link could not be opened: the app says so.
    OpenRefused,
    /// `OsRequest::ClearCrashNote` finished (`true` = removed from `localStorage`).
    CrashNoteCleared(bool),
    /// The text could not be put on the clipboard: the app says so.
    CopyFailed,
    /// Text returned asynchronously by `OsRequest::ReadClipboard`: `App::on_clipboard_paste`.
    ClipboardPaste {
        id: u64,
        text: String,
    },
    /// The browser's storage estimate for the doctor opened as `generation`
    /// (`OsRequest::EstimateStorage`): `App::on_storage_estimate`.
    StorageEstimate {
        generation: u64,
        estimate: Option<StorageEstimate>,
    },
    /// Reading text from the clipboard (`OsRequest::ReadClipboard`) failed or was refused.
    PasteFailed {
        id: u64,
    },
    /// The browser answered the question about notifications.
    NotificationPermission(NotificationPermission),
    /// The browser's answer to `OsRequest::PushSubscribe`: `App::on_push_subscribed`.
    PushSubscribed {
        request: u64,
        result: Result<PushSubscription, PushSubscribeFailure>,
    },
    /// The browser's answer to `OsRequest::PushUnsubscribe`: `App::on_push_unsubscribed`.
    PushUnsubscribed {
        request: u64,
        dropped: Option<PushSubscription>,
    },
    /// The service worker said that the browser changed the push subscription:
    /// `App::on_push_changed`.
    PushChanged,
    /// The service worker showed a push (and set the app's badge from its count): the
    /// page writes its own badge again.
    PushShown,
    /// The user clicked a browser notification (via `sw.js` or the fallback `Notification`).
    NoticeClick(NoticeClick),
    /// Notifications could not be shown (after any worker wait and fallback attempt).
    NotificationFailed(NotificationFailure),
    /// The browser service worker's update prompt changed.
    UpdateBanner(UpdateBanner),
    /// Adjusts browser font size by `delta` CSS pixels (`10..=24`).
    StepTextSize(i8),
    /// A browser `createImageBitmap` decode completed (`OsRequest::DecodeImage`).
    BrowserImageDecoded {
        id: u64,
        result: Result<(u32, u32), String>,
    },
    /// Small RGBA pixels sampled from a browser `ImageBitmap` (`OsRequest::SampleBitmapRgba`).
    BrowserImageRgba {
        id: u64,
        sampled: Option<(u32, u32, Vec<u8>)>,
    },
    /// An oversized (`> 512×512`) fallback avatar finished browser-side downscaling
    /// (`OsRequest::DownscaleAvatar`).
    BrowserAvatarScaled {
        id: u64,
        result: Result<(Vec<u8>, &'static str), matrix_rat_engine::engine::AvatarScaleError>,
    },
    /// An active avatar `<img>` fired its `load` event: reset any retry backoff.
    AvatarImageLoaded(u64),
    /// An active avatar `<img>` fired an `error` event: invalidate its slots/URL and back off.
    AvatarImageFailed(u64),
    /// A compressed animation `Blob` was stored under `anim_id` in `AnimBlobCache`.
    BrowserAnimStored(u64),
    /// Compressed animation `Blob`s for these `anim_id`s were evicted from `AnimBlobCache`.
    BrowserAnimEvicted(Vec<u64>),
    /// Storing `anim_id` was refused because pinned visible GIFs fill `AnimBlobCache`.
    BrowserAnimNoRoom(u64),
    /// An animated picture `<img>` fired `error`: drop its `Blob` and mark unplayable.
    AnimLoadFailed(u64),
    /// Flush the active room or thread draft immediately (`visibilitychange(hidden)`,
    /// `pagehide`): it goes to the store, by the worker. What that has not confirmed as the page
    /// goes is left beside it (`Shell::leave_drafts`); a page that stops leaves nothing.
    FlushDraft,
    /// The page's audio element said something of the sound it plays: `App::on_audio`.
    Audio(PlayerUpdate),
    /// The page's `<video>` overlay reported an event: `App::on_video`.
    Video(VideoUpdate),
    /// The user clicked `"Download original"` inside `#video-overlay`.
    VideoDownload,
    /// The page is hiding (`pagehide` / bfcache): close the engine's video state after
    /// the DOM `<video>` overlay and `blob:` URLs were already torn down synchronously.
    CloseVideo,
    /// Native HTML `#emoji-overlay` and `#quick-react-pill` actions.
    EmojiQuery(String),
    EmojiCategory(EmojiCategory),
    EmojiScrollCategory(EmojiCategory),
    EmojiSelect(usize),
    EmojiPick {
        index: usize,
        rev: u64,
        keep_open: bool,
        /// Of an Enter, whether it was pressed or is held; `None` for a click.
        enter: Option<KeyEventKind>,
    },
    EmojiVisibleEmotes(Vec<usize>),
    EmojiTogglePack(usize),
    EmojiClose,
    QuickReactPick(usize),
    QuickReactMore,
    /// The browser voice recorder reported progress, completion, or failure: `App::on_recording`.
    Recording(RecordUpdate),
    /// The tab became hidden (`visibilitychange`): stop and keep any active voice recording.
    StopRecording,
    /// The page is hiding (`pagehide` / bfcache): clear the engine's voice recording state
    /// after microphone tracks were already stopped synchronously.
    CancelRecording,
    /// Wake or restart the Matrix worker's sync after returning from background / offline.
    NudgeSync,
    /// The browser has no network (`offline`).
    NetworkGone,
    /// Pause the Matrix worker's sync and send queue before the browser freezes the tab.
    PauseSync,
    /// Resume the Matrix worker's sync and send queue after unfreezing and re-acquiring lock.
    ResumeSync,
    /// The lazy-fetched `syntaxes-*.packdump` was installed into `highlight`.
    SyntaxesLoaded,
}

impl Work {
    /// Whether the page's text field is written anew after it, also in the middle of a
    /// composition ([`Shell::sync_field`]): after what puts text into the app or takes the keys
    /// elsewhere. Not after what the field said itself, nor after what comes by itself while
    /// somebody types. Every work is named, so that a new one has to be placed.
    fn rewrites_field(&self) -> bool {
        match self {
            Self::Input(event) => {
                !matches!(event, InputEvent::Edit { .. } | InputEvent::Scroll { .. })
            }
            Self::Touch(..)
            | Self::Files(..)
            | Self::ReadingFiles(_)
            | Self::OpenRefused
            | Self::CrashNoteCleared(_)
            | Self::CopyFailed
            | Self::ClipboardPaste { .. }
            | Self::PasteFailed { .. }
            | Self::NotificationPermission(_)
            | Self::NoticeClick(_)
            | Self::NotificationFailed(_)
            | Self::EmojiPick { .. }
            | Self::EmojiClose
            | Self::QuickReactPick(_)
            | Self::QuickReactMore => true,
            Self::ComposerSelection(_)
            | Self::ClearRoomFilterActive
            | Self::Tick
            | Self::Deadlines
            | Self::Scheme(_)
            | Self::ReducedMotion(_)
            | Self::StorageEstimate { .. }
            | Self::PushSubscribed { .. }
            | Self::PushUnsubscribed { .. }
            | Self::PushChanged
            | Self::PushShown
            | Self::UpdateBanner(_)
            | Self::StepTextSize(_)
            | Self::BrowserImageDecoded { .. }
            | Self::BrowserImageRgba { .. }
            | Self::BrowserAvatarScaled { .. }
            | Self::AvatarImageLoaded(_)
            | Self::AvatarImageFailed(_)
            | Self::BrowserAnimStored(_)
            | Self::BrowserAnimEvicted(_)
            | Self::BrowserAnimNoRoom(_)
            | Self::AnimLoadFailed(_)
            | Self::FlushDraft
            | Self::Audio(_)
            | Self::Video(_)
            | Self::VideoDownload
            | Self::CloseVideo
            | Self::EmojiQuery(_)
            | Self::EmojiCategory(_)
            | Self::EmojiScrollCategory(_)
            | Self::EmojiSelect(_)
            | Self::EmojiVisibleEmotes(_)
            | Self::EmojiTogglePack(_)
            | Self::Recording(_)
            | Self::StopRecording
            | Self::CancelRecording
            | Self::NudgeSync
            | Self::NetworkGone
            | Self::PauseSync
            | Self::ResumeSync
            | Self::SyntaxesLoaded => false,
        }
    }
}

/// The open room's ID in `sessionStorage`: this tab's alone, gone with it.
const OPEN_ROOM_KEY: &str = "mr.open_room";
/// When this tab loaded itself again after a refused write, there too (`loadAgainWithin` in
/// `web/crash_overlay.js`).
const LOAD_AGAIN_KEY: &str = "mr.load_again";

/// What the app asked for during a piece of work, carried out once it is no longer
/// borrowed.
#[derive(Default)]
struct Effects {
    requests: Vec<OsRequest>,
    notices: Option<ReadyNotices>,
    open_room: Option<String>,
    /// It may be a recovery key: wiped once the browser has it.
    copy: Option<Zeroizing<String>>,
    title: Option<String>,
    badge: Option<u32>,
    want_syntaxes: bool,
    quit: bool,
}

impl Effects {
    fn take(app: &mut App) -> Self {
        let ready = app.take_notices_with_icons();
        let notices = (!ready.items.is_empty() || !ready.reminders.is_empty()).then_some(ready);
        Self {
            requests: app.take_os_requests(),
            notices,
            open_room: app.room_to_remember().map(str::to_owned),
            copy: app.take_pending_copy(),
            title: None,
            badge: None,
            want_syntaxes: app.take_want_syntaxes(),
            quit: app.should_quit(),
        }
    }
}

/// A rectangle of cells: column, row, columns, rows.
type CellRect = (u16, u16, u16, u16);
/// See [`Shell::field_place`].
type FieldPlace = (Option<CellRect>, (f32, f32), Option<pointer::Grid>);

pub(crate) struct Shell {
    app: RefCell<App>,
    terminal: RefCell<Terminal<GridBackend>>,
    /// The grid cell `<span>` currently carrying the `mr-cursor` CSS class.
    cursor_el: RefCell<Option<Element>>,
    /// Last measured `(cell_w, cell_h)` published to `:root` (`--mr-cell-w`, `--mr-cell-h`,
    /// `--mr-wide-scale`).
    cell_metrics: Cell<Option<(f32, f32)>>,
    /// Cached grid geometry for zero-reflow mouse hover cursor mapping on `pointermove`.
    cached_grid: Cell<Option<pointer::Grid>>,
    /// For which text target, cell size and grid the field on a computer was last laid over.
    field_place: Cell<Option<FieldPlace>>,
    /// Last hover cursor hint applied to `#term` (`mr-cursor-*`).
    last_cursor: Cell<CursorHint>,
    /// Last hovered grid cell under a non-touch pointer, re-evaluated on `draw()`.
    last_hover_cell: Cell<Option<(u16, u16)>>,
    /// Whether a non-touch mouse/pen press is currently held on `#term` (keeps the
    /// drag-start hover cursor across redraws until release).
    pointer_held: Cell<bool>,
    /// Work that came while other work was under way.
    queue: RefCell<VecDeque<(Work, GestureFocus)>>,
    /// Work is under way (a listener's, or a frame's): new work waits in the queue.
    busy: Cell<bool>,
    /// An animation frame is asked for.
    frame_asked: Cell<bool>,
    /// Handle returned by `requestAnimationFrame`, cancelled on clean stop.
    raf_id: Cell<Option<i32>>,
    /// Whether `window.CloseWatcher` is supported in this browser (primary Android Back
    /// mechanism; avoids Chromium's history-manipulation intervention on nested Backs).
    use_close_watcher: bool,
    /// Active `CloseWatcher` instance when `use_close_watcher` is true and an overlay is open.
    close_watcher: RefCell<Option<dom::ActiveCloseWatcher>>,
    /// Monotonic id guarding against stale `"close"` callbacks.
    close_watcher_seq: Cell<u64>,
    /// Set if `new CloseWatcher()` failed while the current overlay stays open.
    close_watcher_failed: Cell<bool>,
    /// Single-sentinel `history.pushState` / `popstate` fallback for browsers without
    /// `CloseWatcher`; also stores the `disabled` flag on stop/reload for both paths.
    overlay_history: Cell<page::OverlayHistory>,
    /// The phone's Back, however the page is asked: whether the keyboard had one already.
    back: Cell<back::Back>,
    /// The next animation frame must run a full grid draw (`Shell::draw`).
    grid_draw_needed: Cell<bool>,
    /// The next animation frame must repaint the zoomed/panned viewer canvas (coalesced to
    /// one repaint per vsync without triggering a full grid draw when nothing else changed).
    viewer_repaint_pending: Cell<bool>,
    /// The animation frame's callback, made once (receives the browser's rAF timestamp).
    on_frame: OnceCell<Closure<dyn FnMut(f64)>>,
    /// The size the app was last told (`Resize`).
    told: Cell<Option<Size>>,
    /// The `window_title` setting as it was at the last frame.
    title_on: Cell<bool>,
    /// Last `App::theme_rev()` mirrored to `:root`'s `--mr-*` CSS custom properties.
    theme_rev: Cell<Option<u64>>,
    /// Current browser color scheme (`prefers-color-scheme`).
    color_scheme: Cell<ColorScheme>,
    /// Set when `Work::Scheme` arrives so `terminal` theme can update fallback cell colors.
    scheme_changed: Cell<bool>,
    /// Last fallback `(fg, bg)` passed to `DomBackend::set_default_colors`.
    default_colors: Cell<DefaultCellColors>,
    /// The search deadline a timer waits for.
    armed: Cell<Option<Instant>>,
    /// Visibility setting for the engine-drawn key bar (`auto`, `always`, `never`).
    keybar_mode: KeyBarMode,
    /// Primary pointer coarseness (`matchMedia("(pointer: coarse)")`) plus the most recent
    /// observed `PointerEvent.pointerType` (`"touch"` vs `"mouse"`).
    pointer_modality: Cell<field::PointerModality>,
    /// The keys that speak for a real keyboard, for what Enter does in the composer on a phone;
    /// to be asked through `Shell::hardware_keyboard` (`input.rs`), which knows of the phone's own.
    hardware_keyboard: Cell<field::HardwareKeyboard>,
    /// Whether this shell runs the `?demo` room instead of a real Matrix session.
    demo: bool,
    /// The app quit: the page shows so, and nothing more is done.
    closed: Cell<bool>,
    /// The store refused a draft after the page had stopped, when the app hears of nothing.
    draft_refused: Rc<Cell<bool>>,
    /// The drafts that the store had not confirmed as a page went. `None` in the demo.
    drafts_left: Option<DraftsLeft<LocalStore>>,
    /// What the loader was last told: the page may load again by itself.
    by_itself: Cell<bool>,
    /// The browser was asked to keep the page's storage (once, at the first login).
    storage_kept: Cell<bool>,
    /// The worker, to wait for its end when another page takes over (`lock`).
    worker: Option<MatrixHandle>,
    /// The hidden file picker and the sequential reader for picked/pasted/dropped files.
    files: files_dom::Files,
    /// Once-guards for notification delivery failures.
    notify: RefCell<DeliveryState>,
    /// Shared fallback notification closures and active fallback handles by opaque tag.
    notify_dom: RefCell<notify_dom::NotifyDom>,
    /// Last room ID observed open in the chat pane (for clearing room notifications).
    last_open_room: RefCell<Option<String>>,
    /// Active room ID tracked across ticks/events so room switches cancel pending IME re-reads.
    last_room_id: RefCell<Option<String>>,
    /// Native HTML text field (`#field-text`, `#field-line`, `#field-secret`) and Send button (`#field-send`).
    field: field_dom::TextField,
    /// Browser picture avatar `<img>` overlay layer (`#avatars`).
    avatars: RefCell<avatars_dom::AvatarLayer>,
    /// Single-layer browser backdrop dim behind popups and Help (`#backdrop`).
    backdrop: RefCell<backdrop_dom::BackdropLayer>,
    /// Big emoji over the grid's cells (`#avatars`).
    jumbo: RefCell<jumbo_dom::JumboLayer>,
    /// Browser real message and viewer `<canvas>` picture overlay layer (`#avatars`).
    pictures: RefCell<pictures_dom::PictureLayer>,
    /// Whether `#term` currently carries the `.mr-viewer-open` class.
    viewer_open: Cell<bool>,
    /// Last active viewer picture ID, used to reset [`Self::viewer_zoom`] when switching pictures.
    last_viewer_id: Cell<Option<u64>>,
    /// Last active viewer entry generation, resetting [`Self::viewer_zoom`] immediately on
    /// picture step even before the next image finishes decoding.
    last_viewer_gen: Cell<Option<u64>>,
    /// Active pinch-to-zoom & 1-finger pan transform inside the picture viewer (`1.0x..=5.0x`).
    viewer_zoom: RefCell<pointer::ViewerZoom>,
    /// Last `App::text_size()` mirrored to `:root`'s `--mr-font-size`.
    text_size: Cell<u8>,
    /// Active touch swipe inertia glide state (stepped inside `Shell::frame`).
    glide: RefCell<pointer::ScrollGlide>,
    /// The key of the key bar that a finger or the mouse is held on. Here and not with the
    /// listener, so that it ends with the session.
    pub(crate) bar_hold: Cell<Option<BarHold>>,
    /// Decoded `ImageBitmap` store for browser message pictures (`OsRequest::DecodeImage`).
    bitmaps: RefCell<bitmaps::BitmapStore>,
    /// Bounded concurrent `createImageBitmap` queue (max 2 concurrent decodes).
    decode_queue: RefCell<bitmaps::DecodeQueue>,
    /// Strict concurrency-1 queue for browser avatar downscales / animation freezes.
    avatar_downscale_queue: RefCell<bitmaps::AvatarDownscaleQueue<web_sys::Blob>>,
    /// `matchMedia("(resolution: <dpr>dppx)")` watcher for DPR-only changes.
    dpr_watch: listen::DprWatch,
    /// Page Lifecycle `"freeze"` / `"resume"` listeners with `Drop` cleanup.
    lifecycle_watch: listen::LifecycleWatch,
    /// `matchMedia("(prefers-reduced-motion: reduce)")` watcher with `Drop` cleanup.
    motion_watch: listen::MotionWatch,
    /// Whether `document.hidden` was true on the last visibility/pagehide event.
    document_hidden: Cell<bool>,
    /// Whether the browser window currently holds focus.
    window_focused: Cell<bool>,
    /// The visual viewport and the pin last written for it (`--vv-*`), shared with its
    /// listeners; `None` in a browser without a visual viewport.
    viewport_watch: Option<Rc<listen::ViewportWatch>>,
    /// Last Badging API count sent to `navigator.setAppBadge` / `clearAppBadge`.
    badge: Cell<page::BadgeSync>,
    /// Rate-limiter for sync nudges on return from background (`<= once per 2 s`).
    sync_nudge: Cell<page::SyncNudgeGate>,
    /// The `<audio>` element voice and audio messages play in; `None` where the browser
    /// has none (then the app offers none) or once the shell stops and drops it.
    audio: RefCell<Option<Rc<audio_dom::AudioOut>>>,
    /// The static `#video-overlay` / `#video-player` element videos play in; `None` if
    /// missing from `index.html`.
    video: Option<video_dom::VideoOut>,
    /// Last `App::video_interactive()` state mirrored for DOM listeners.
    video_interactive: Cell<bool>,
    /// Static native HTML `#emoji-overlay` and `#quick-react-pill` handles.
    emoji: Option<emoji_dom::EmojiOverlay>,
    /// Opt-in browser voice message recorder (requests mic only when the user records).
    voice: voice_dom::VoiceRecorder,
    /// Lazy-loaded `syntect` syntax pack fetch state (`syntaxes-<hash>.packdump`).
    syntaxes_state: Cell<page::SyntaxFetchState>,
}

/// A start that failed: its kind (for the console), and the handle of the worker it had
/// started, which is told to end (`lock` waits for that before another page may run the
/// session).
pub(crate) type Failed = (&'static str, Option<MatrixHandle>);

impl Shell {
    /// The most one file the app sends ([`App::send_limit`]: 100 MiB, or the server's
    /// limit where that is smaller): no larger file is read. While the app is busy
    /// (never between two of its tasks), the browser's own; the app checks again.
    pub(crate) fn send_limit(&self) -> u64 {
        self.app
            .try_borrow()
            .map_or(BROWSER_SEND_LIMIT, |app| app.send_limit())
    }

    /// Bytes currently held in wasm memory by pending/in-flight browser attachments when
    /// the app can be borrowed (`None` if the app is busy).
    pub(crate) fn try_pending_browser_bytes(&self) -> Option<u64> {
        self.app
            .try_borrow()
            .ok()
            .map(|app| app.pending_browser_bytes())
    }

    /// Bytes currently held in wasm memory by pending/in-flight browser attachments
    /// (`App::pending_browser_bytes`). Fails closed to `u64::MAX` if the app is busy so
    /// incoming files spill safely to `Source::Picked` instead of being read whole and
    /// later refused.
    pub(crate) fn pending_browser_bytes(&self) -> u64 {
        crate::files::fail_closed_pending_bytes(self.try_pending_browser_bytes())
    }

    /// Where files chosen now go (`App::file_place`); `None` while the app is busy.
    pub(crate) fn file_place(&self) -> Option<FilePlace> {
        self.app.try_borrow().ok().map(|app| app.file_place())
    }

    #[cfg(feature = "bench-pictures")]
    pub(crate) fn with_app_mut<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        let mut app = self.app.borrow_mut();
        f(&mut app)
    }

    #[cfg(feature = "bench-pictures")]
    pub(crate) fn kick_frame(self: &Rc<Self>) {
        self.settle();
    }

    /// Whether nothing more is to be done: the app quit, or the module stopped.
    pub(crate) fn stopped(&self) -> bool {
        self.closed.get() || STOPPED.load(Ordering::Relaxed)
    }

    pub(crate) fn files(&self) -> &files_dom::Files {
        &self.files
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy.get()
    }

    /// Does `work` now, or, if other work is under way (a DOM call of its effects fired
    /// this event), right after it.
    pub(crate) fn run(self: &Rc<Self>, work: Work) {
        self.run_gesture(work, GestureFocus::None);
    }

    /// As [`Self::run`], carrying gesture context for synchronous native field focus.
    pub(crate) fn run_gesture(self: &Rc<Self>, work: Work, gesture: GestureFocus) {
        if self.stopped() {
            return;
        }
        if matches!(&work, Work::Input(event) if pointer::ends_glide(event)) {
            self.cancel_glide();
        }
        self.queue.borrow_mut().push_back((work, gesture));
        if self.busy.replace(true) {
            return;
        }
        // `wasm32-unknown-unknown` builds with `panic=abort`, so a Rust `Drop` guard
        // cannot intercept a JS throw or trap; match `frame()` and clear `busy` directly.
        self.drain();
        self.busy.set(false);
        self.settle();
    }

    fn note_room_changed(&self, app: &App) -> bool {
        self.last_room_id.try_borrow_mut().is_ok_and(|mut prev| {
            let next_room = app.open_room_id();
            if prev.as_deref() != next_room {
                *prev = next_room.map(str::to_owned);
                true
            } else {
                false
            }
        })
    }

    /// Runs one bounded synchronous batch of coalesced [`MatrixEvent`]s from `held`,
    /// running `carry_out`, `sync_field`, and `settle` once for the batch without ever
    /// holding `busy` across `.await`. Returns `false` once the shell has stopped.
    fn run_matrix_batch(self: &Rc<Self>, held: &mut HeldEvents) -> bool {
        if self.stopped() {
            return false;
        }
        if held.is_empty() {
            return true;
        }
        if self.busy.replace(true) {
            // Never: a task does not run inside a listener or a frame. They stay in `held`
            // for its next turn.
            return true;
        }
        if let Some(event) = held.peek().filter(|event| page::is_session_ended(event)) {
            self.on_session_ended(event);
        }
        let mut logged_in = false;
        let mut reconnected = false;
        let mut room_changed = false;
        let (stop, effects) = {
            let mut app = self.app.borrow_mut();
            let mut batch = EventBatch::begin(page::MATRIX_BATCH, |event| {
                if matches!(event, MatrixEvent::LoggedIn { .. }) {
                    logged_in = true;
                }
                if matches!(event, MatrixEvent::Sync(SyncStatus::Synced)) {
                    reconnected = true;
                }
                app.on_matrix(event);
                if self.note_room_changed(&app) {
                    room_changed = true;
                }
                app.should_quit()
            });
            batch.give_held(held);
            (batch.end(), self.take_effects(&mut app))
        };
        if let Some(stop) = stop {
            self.busy.set(false);
            self.stop(match stop {
                // Not that a panic comes this far here: it ends the module, and the page's own
                // hook says so.
                WorkerStop::Crashed => "matrix-rat stopped unexpectedly.",
                WorkerStop::NeedsRestart => {
                    "Previous connection did not finish shutting down; please reload."
                }
            });
            return false;
        }
        if room_changed {
            self.cancel_composition_state();
        }
        self.carry_out(effects);
        if reconnected && page::syntax_should_retry_on_reconnect(self.syntaxes_state.get()) {
            self.syntaxes_state.set(page::SyntaxFetchState::Idle);
            self.maybe_fetch_syntaxes();
        }
        if logged_in {
            self.on_logged_in();
        }
        self.sync_field(GestureFocus::None, false);
        self.drain();
        self.busy.set(false);
        self.settle();
        !self.stopped()
    }

    /// Does the work in the queue, each with its effects.
    fn drain(self: &Rc<Self>) {
        loop {
            if self.stopped() {
                self.queue.borrow_mut().clear();
                return;
            }
            let next = self.queue.borrow_mut().pop_front();
            let Some((work, gesture)) = next else {
                return;
            };
            self.apply_work(work, gesture);
        }
    }

    /// Runs one piece of work with its effects while `busy` is held (shared by [`drain`]
    /// and the frame-aligned inertia glide step in [`frame`]).
    fn apply_work(self: &Rc<Self>, work: Work, gesture: GestureFocus) {
        let is_tick = matches!(work, Work::Tick);
        if matches!(&work, Work::Input(event) if field::cancels_composition(event)) {
            self.cancel_composition_state();
        }
        let force_sync = work.rewrites_field();
        let avatar_loaded_active = matches!(
            work,
            Work::AvatarImageLoaded(id)
                if self
                    .avatars
                    .try_borrow()
                    .is_ok_and(|avatars| avatars.contains_avatar(id))
        );
        let avatar_failed = if let Work::AvatarImageFailed(id) = work {
            self.avatars
                .try_borrow_mut()
                .is_ok_and(|mut avatars| avatars.invalidate_id(id))
        } else {
            false
        };
        if let Work::AnimLoadFailed(anim_id) = work {
            self.drop_failed_anim(anim_id);
        }
        // A key or a paste that the app gets goes for what is selected in the field. Read
        // before the app is borrowed.
        let selected = matches!(
            work,
            Work::ClipboardPaste { .. }
                | Work::Input(InputEvent::Key(_) | InputEvent::Shell(ShellCommand::Enter))
        )
        .then(|| self.field.selected())
        .flatten();
        let mut given_up = false;
        let (effects, room_changed) = {
            let mut app = self.app.borrow_mut();
            match work {
                Work::Input(event) => {
                    // The permission may have been changed in the browser's own
                    // settings while another window had the focus.
                    let gained = matches!(event, InputEvent::FocusGained);
                    if let Some(selected) = &selected {
                        given_up = app.on_event_selected(event, selected.as_text());
                    } else {
                        app.on_event(event);
                    }
                    if gained {
                        app.on_notification_permission(dom::notification_permission());
                    }
                }
                Work::Touch(mouse, touch) => app.on_touch(mouse, touch),
                Work::ComposerSelection(range) => app.set_composer_selection(range),
                Work::ClearRoomFilterActive => {
                    let _ = app.clear_room_filter_active();
                }
                Work::Tick => app.on_tick(),
                // Each does its search only if its deadline has come.
                Work::Deadlines => {
                    app.tick_searches();
                }
                Work::Scheme(scheme) => {
                    self.color_scheme.set(scheme);
                    self.scheme_changed.set(true);
                    app.on_color_scheme(scheme);
                }
                Work::ReducedMotion(reduced) => {
                    app.set_reduced_motion(reduced);
                }
                Work::Files(place, files) => app.on_files_for(&place, files),
                Work::ReadingFiles(count) => app.set_reading_files(count),
                Work::OpenRefused => app.on_open_refused(),
                Work::CrashNoteCleared(cleared) => app.finish_clear_crash_note(cleared),
                Work::CopyFailed => app.on_copy_failed(),
                Work::ClipboardPaste { id, text } => {
                    if let Some(selected) = &selected {
                        given_up = app.on_clipboard_paste_selected(id, text, selected.as_text());
                    } else {
                        app.on_clipboard_paste(id, text);
                    }
                }
                Work::PasteFailed { id } => app.on_paste_failed(id),
                Work::StorageEstimate {
                    generation,
                    estimate,
                } => app.on_storage_estimate(generation, estimate),
                Work::NotificationPermission(permission) => {
                    app.on_notification_permission(permission);
                }
                Work::PushSubscribed { request, result } => {
                    app.on_push_subscribed(request, result);
                }
                Work::PushUnsubscribed { request, dropped } => {
                    app.on_push_unsubscribed(request, dropped);
                }
                Work::PushChanged => app.on_push_changed(),
                // The effects after it carry the page's count (`take_effects`).
                Work::PushShown => self.forget_badge(),
                Work::NoticeClick(click) => {
                    app.on_matrix(MatrixEvent::NoticeClicked {
                        room_id: click.room_id,
                        event: click.event,
                    });
                }
                Work::NotificationFailed(failure) => {
                    app.on_notification_failed(failure);
                }
                Work::UpdateBanner(banner) => app.set_update_banner(banner),
                Work::StepTextSize(delta) => {
                    app.step_text_size(delta);
                }
                Work::BrowserImageDecoded { id, result } => {
                    app.on_browser_image_decoded(id, result);
                }
                Work::BrowserImageRgba { id, sampled } => match sampled {
                    Some((w, h, rgba)) => app.on_browser_image_rgba(id, w, h, rgba),
                    None => app.on_browser_image_rgba(id, 0, 0, Vec::new()),
                },
                Work::BrowserAvatarScaled { id, result } => {
                    app.on_browser_avatar_scaled(id, result);
                }
                Work::AvatarImageLoaded(id) => {
                    if avatar_loaded_active {
                        app.on_browser_avatar_succeeded(id);
                    }
                }
                Work::AvatarImageFailed(id) => {
                    if avatar_failed {
                        app.on_browser_avatar_failed(id);
                    }
                }
                Work::BrowserAnimStored(anim_id) => app.on_browser_anim_stored(anim_id),
                Work::BrowserAnimEvicted(anim_ids) => app.on_browser_anim_evicted(&anim_ids),
                Work::BrowserAnimNoRoom(anim_id) => app.on_browser_anim_no_room(anim_id),
                Work::AnimLoadFailed(anim_id) => app.on_browser_anim_failed(anim_id),
                Work::FlushDraft => app.flush_draft(),
                Work::NudgeSync => app.nudge_sync(),
                Work::NetworkGone => app.network_gone(),
                Work::PauseSync => app.pause_sync(),
                Work::ResumeSync => app.resume_sync(),
                Work::SyntaxesLoaded => app.on_syntaxes_loaded(),
                Work::Audio(update) => app.on_audio(update),
                Work::Video(update) => app.on_video(update),
                Work::VideoDownload => app.save_video_original(),
                Work::CloseVideo => app.close_video(),
                Work::EmojiQuery(query) => app.emoji_set_query(query),
                Work::EmojiCategory(category) => app.emoji_set_category(category),
                Work::EmojiScrollCategory(category) => app.emoji_note_scroll_category(category),
                Work::EmojiSelect(index) => app.emoji_select(index),
                Work::EmojiPick {
                    index,
                    rev,
                    keep_open,
                    enter: None,
                } => app.emoji_pick_at(index, rev, keep_open),
                Work::EmojiPick {
                    index,
                    rev,
                    keep_open,
                    enter: Some(kind),
                } => app.emoji_enter_at(index, rev, keep_open, kind),
                Work::EmojiVisibleEmotes(indices) => app.set_browser_visible_emotes(indices),
                Work::EmojiTogglePack(section_idx) => app.emoji_toggle_pack_global(section_idx),
                Work::EmojiClose => app.emoji_close(),
                Work::QuickReactPick(slot_idx) => app.quick_react_pick(slot_idx),
                Work::QuickReactMore => app.quick_react_more(),
                Work::Recording(update) => app.on_recording(update),
                Work::StopRecording => app.stop_browser_recording(),
                Work::CancelRecording => app.cancel_browser_recording(),
            }
            let room_changed = self.note_room_changed(&app);
            // The sync below never writes over a range, which the user may have selected just now:
            // one that is given up goes here.
            if given_up && let Some(now) = app.text_focus() {
                self.field.put_caret(now.text(), now.cursor());
            }
            (self.take_effects(&mut app), room_changed)
        };
        if room_changed {
            self.cancel_composition_state();
        }
        self.carry_out(effects);
        if is_tick
            && self
                .pictures
                .try_borrow()
                .is_ok_and(|pictures| pictures.dpr_changed(dom::device_pixel_ratio()))
        {
            // Fallback for environments (such as Chromium CDP's DPR-only metric override)
            // where `devicePixelRatio` changes without dispatching `MediaQueryList.change`.
            self.on_dpr_change();
        }
        self.sync_field(gesture, force_sync);
    }

    /// After the work: a frame if the app changed, a timer for the earliest search
    /// deadline, and whether something is being sent, for the update prompt.
    fn settle(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let (dirty, deadline, held, stored, theme_update, scheme_colors, text_size_update) = {
            let mut app = self.app.borrow_mut();
            let deadline = app.search_deadline();
            let rev = app.theme_rev();
            let theme_update = (self.theme_rev.get() != Some(rev)).then(|| {
                self.theme_rev.set(Some(rev));
                app.page_colors()
            });
            self.keep_what_still_waits(&mut app);
            let scheme_colors = (theme_update.is_none() && self.scheme_changed.replace(false))
                .then(|| app.page_colors());
            let next_text_size = app.text_size();
            // For the stopped page's "Copy unsent draft".
            crate::written::mirror(app.composer_text());
            let text_size_update = (self.text_size.get() != next_text_size).then(|| {
                self.text_size.set(next_text_size);
                next_text_size
            });
            (
                app.take_dirty(),
                deadline,
                app.reload_held(),
                !self.draft_refused.get() && app.drafts_stored(),
                theme_update,
                scheme_colors,
                text_size_update,
            )
        };
        if let Some(colors) = theme_update {
            self.apply_theme_colors(colors);
        } else if let Some(colors) = scheme_colors {
            self.apply_default_cell_colors(colors);
        }
        if let Some(px) = text_size_update {
            dom::apply_text_size(px);
            dom::dispatch_resize();
        }
        // An update waits while something is being sent, or anything else a reload
        // would lose (also one that another tab's Reload started).
        service_worker::sending(held);
        // And the loader, which cannot ask a module that ended in a trap.
        let by_itself = stored && !held;
        if self.by_itself.replace(by_itself) != by_itself {
            dom::note_by_itself(by_itself);
        }
        self.sync_overlay_history();
        if dirty {
            self.ask_frame();
        }
        if let Some(deadline) = deadline {
            self.arm(deadline);
        }
    }

    /// Schedules the shared animation frame callback if none is pending.
    fn schedule_frame(&self) {
        if self.stopped() || self.frame_asked.replace(true) {
            return;
        }
        let asked = self
            .on_frame
            .get()
            .zip(dom::window())
            .map(|(on_frame, window)| {
                window.request_animation_frame(on_frame.as_ref().unchecked_ref())
            });
        match asked {
            Some(Ok(id)) => self.raf_id.set(Some(id)),
            _ => {
                self.raf_id.set(None);
                self.frame_asked.set(false);
            }
        }
    }

    /// Asks for one full animation frame, if none is asked for yet. Every window resize
    /// asks for one, dirty or not: ratzilla takes its grid out of the page on a resize and
    /// puts it back only in its next draw.
    pub(crate) fn ask_frame(&self) {
        if self.stopped() {
            return;
        }
        self.grid_draw_needed.set(true);
        self.schedule_frame();
    }

    /// Asks for one coalesced viewer-canvas repaint on the next animation frame.
    fn ask_viewer_repaint(&self) {
        if self.stopped() {
            return;
        }
        self.viewer_repaint_pending.set(true);
        self.schedule_frame();
    }

    /// The animation frame: advance touch inertia glide first so it draws on THIS vsync
    /// (zero extra frame lag), then draw (or repaint viewer), drain queued work, and
    /// schedule the next frame if glide is still decaying.
    fn frame(self: &Rc<Self>, now_ms: f64) {
        self.frame_asked.set(false);
        self.raf_id.set(None);
        if self.stopped() {
            self.grid_draw_needed.set(false);
            self.viewer_repaint_pending.set(false);
            self.cancel_glide();
            return;
        }
        if self.busy.replace(true) {
            // Never: a frame does not run inside a listener. Drawn in the next one.
            self.schedule_frame();
            return;
        }
        let cell_height = self.cell_metrics.get().map_or(0.0, |(_, h)| f64::from(h));
        let (glide_step, glide_active) = match self.glide.try_borrow_mut() {
            Ok(mut glide) => (glide.step(now_ms, cell_height), glide.is_active()),
            Err(_) => (None, false),
        };
        if let Some((lines, (column, row))) = glide_step {
            self.apply_work(
                Work::Input(InputEvent::Scroll { column, row, lines }),
                GestureFocus::None,
            );
            if self.app.borrow_mut().take_dirty() {
                self.grid_draw_needed.set(true);
            }
        }
        let draw_grid = self.grid_draw_needed.replace(false);
        let repaint_viewer = self.viewer_repaint_pending.replace(false);
        if draw_grid {
            let effects = self.draw();
            self.carry_out(effects);
        } else if repaint_viewer {
            self.repaint_viewer_only();
        }
        self.drain();
        self.busy.set(false);
        self.settle();
        // The emoji picker, a video or a button may have had the focus and gone with this frame.
        self.recover_field_focus();
        if glide_active && !self.stopped() && self.glide.try_borrow().is_ok_and(|g| g.is_active()) {
            self.schedule_frame();
        }
    }

    /// Tells the app a new size, draws it and takes what it asked for meanwhile.
    fn draw(&self) -> Effects {
        let mut app = self.app.borrow_mut();
        let mut terminal = self.terminal.borrow_mut();
        // The size ratzilla measured on the last resize, which it builds in this draw
        // (`DomBackend::size` already says it): the app hears of it first.
        if let Ok(size) = terminal.size()
            && self.told.get() != Some(size)
        {
            self.told.set(Some(size));
            app.on_event(InputEvent::Resize(size.width, size.height));
        }
        let dpr = dom::device_pixel_ratio();
        let term_rect = dom::term_rect();
        let viewport_px = term_rect
            .map(|(_, _, w, h)| (w, h))
            .unwrap_or_else(dom::viewport_css_px);
        let cell_size = terminal.backend().cell_size_css_px();
        app.set_browser_metrics(cell_size.0, cell_size.1, dpr, viewport_px);
        // This frame draws whatever changed so far.
        let _ = app.take_dirty();
        if app.take_repaint() {
            // Every cell is written again in the draw below.
            #[expect(
                clippy::disallowed_methods,
                reason = "ratzilla's DOM backend asks nothing of a terminal: `clear` only forgets what was drawn"
            )]
            let _ = terminal.clear();
        }
        #[cfg(feature = "bench-pictures")]
        let started = crate::bench::now_ms();
        if terminal.draw(|frame| draw(frame, &mut app)).is_err() {
            dom::log_kind("a frame could not be drawn");
        }
        dom::hide_splash();
        let cell_size = terminal.backend().cell_size_css_px();
        if self.cell_metrics.get() != Some(cell_size) {
            self.cell_metrics.set(Some(cell_size));
            dom::sync_grid_metrics(cell_size.0, cell_size.1);
        }
        if let (Some((left, top, _, _)), Ok(size)) = (term_rect, terminal.size()) {
            self.cached_grid.set(Some(pointer::Grid {
                left,
                top,
                cell_width: f64::from(cell_size.0),
                cell_height: f64::from(cell_size.1),
                columns: size.width,
                rows: size.height,
            }));
        }
        dom::sync_grid_cursor(
            &mut self.cursor_el.borrow_mut(),
            terminal.backend().visible_cursor_element(),
        );
        {
            let mut avatars = self.avatars.borrow_mut();
            avatars.sync(&mut app);
            let screen = self.told.get().map_or((0, 0), |s| (s.width, s.height));
            avatars.sync_clip(app.overlay_cutouts(), screen, cell_size, viewport_px);
        }
        self.backdrop.borrow_mut().sync(app.backdrop_dim());
        self.jumbo.borrow_mut().sync(app.jumbo_placements());
        let viewer_open = app.viewer_open();
        let viewer_gen = app.viewer_generation();
        let viewer_interactive = app.viewer_interactive();
        let active_viewer_id = if viewer_open {
            app.picture_placements()
                .iter()
                .find(|p| matches!(p.kind, PictureKind::Viewer))
                .map(|p| p.id)
        } else {
            None
        };
        if self.viewer_open.get() != viewer_interactive {
            self.viewer_open.set(viewer_interactive);
            dom::set_viewer_open(viewer_interactive);
            if !viewer_interactive && let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
                vz.clear_gesture();
            }
        }
        let mut last_viewer_gen = self.last_viewer_gen.get();
        let mut last_viewer_id = self.last_viewer_id.get();
        let reset = pointer::sync_viewer_zoom(
            &mut last_viewer_gen,
            &mut last_viewer_id,
            viewer_open,
            viewer_gen,
            active_viewer_id,
        );
        self.last_viewer_gen.set(last_viewer_gen);
        self.last_viewer_id.set(last_viewer_id);
        if reset && let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.reset();
        }
        {
            let mut bitmaps = self.bitmaps.borrow_mut();
            let theme_rev = app.theme_rev();
            let viewer_transform = self.viewer_zoom.borrow().transform();
            let animate_allowed =
                !self.document_hidden.get() && self.window_focused.get() && app.pictures_may_move();
            self.pictures.borrow_mut().sync(
                &mut app,
                &mut bitmaps,
                cell_size,
                dpr,
                theme_rev,
                viewer_transform,
                animate_allowed,
            );
        }
        let video_overlay = app.video_overlay();
        let video_interactive = app.video_interactive();
        self.video_interactive.set(video_interactive);
        if let Some(out) = self.video() {
            let bottom_px = f64::from(app.video_bottom_rows()) * f64::from(cell_size.1);
            out.sync(video_overlay.as_ref(), video_interactive, bottom_px);
        }
        let emoji_focus = self.emoji().map_or(emoji_dom::EmojiFocusAct::None, |out| {
            out.sync(
                &mut app,
                cell_size,
                viewport_px,
                self.pointer_modality.get().effective_touch(),
            )
        });
        if video_interactive || self.emoji_interactive() {
            self.reset_hover_cursor();
        } else if !self.pointer_held.get()
            && let Some((col, row)) = self.last_hover_cell.get()
        {
            self.set_term_cursor(app.cursor_kind_at(col, row));
        }
        self.sync_overlay_rect_for(
            app.text_focus_rect(),
            cell_size,
            app.composer_first_row(),
            app.text_size(),
        );
        #[cfg(feature = "bench-pictures")]
        crate::bench::record_draw(crate::bench::now_ms() - started);
        app.after_draw();
        let mut effects = self.take_effects(&mut app);
        effects.title = self.title(&mut app);
        drop(app);
        if let Some(out) = self.emoji() {
            out.apply_focus(emoji_focus);
        }
        effects
    }

    fn take_effects(&self, app: &mut App) -> Effects {
        let mut effects = Effects::take(app);
        let mut badge = self.badge.get();
        effects.badge = badge.update(
            app.window_title_on(),
            app.badge_unread_count(),
            app.is_logged_out(),
        );
        self.badge.set(badge);
        effects
    }

    /// The tab's title to write after a frame, if it changed: the unread count while the
    /// `window_title` setting is on, the page's own title once it is turned off.
    fn title(&self, app: &mut App) -> Option<String> {
        let on = app.window_title_on();
        if self.title_on.replace(on) && !on {
            // Turned on again later, the count is written anew.
            app.window_title_lost();
            return Some(page::TITLE.to_owned());
        }
        if on { app.take_window_title() } else { None }
    }

    /// Does what the app asked: links, the page's address, the clipboard, the title,
    /// the badge, the end.
    fn carry_out(self: &Rc<Self>, effects: Effects) {
        if effects.want_syntaxes {
            self.maybe_fetch_syntaxes();
        }
        // Apply badge updates before `OsRequest::Reload` so logout clears any app badge
        // prior to page navigation.
        if let Some(count) = effects.badge {
            if count == 0 {
                dom::clear_app_badge();
            } else {
                dom::set_app_badge(count);
            }
        }
        for request in effects.requests {
            match request {
                OsRequest::Open(target) => {
                    if !dom::open(&target) {
                        self.run(Work::OpenRefused);
                    }
                }
                // A login by the browser: the page goes to the account service, which
                // sends it back with its answer (to the page's start).
                OsRequest::Navigate(target) => {
                    dom::navigate(&target);
                }
                // After a logout: the page's start deletes the stores the SDK holds open.
                OsRequest::Reload => {
                    self.disable_overlay_history();
                    dom::reload();
                }
                OsRequest::ApplyUpdate => {
                    service_worker::choose_update();
                }
                OsRequest::RaiseWindow(_) => dom::raise(),
                // There is no cache of icon files in the browser.
                OsRequest::ClearNoticeIcons => {}
                OsRequest::ClearCrashNote => {
                    let cleared = dom::local_remove(matrix_rat_engine::engine::crash::STORAGE_KEY);
                    self.run(Work::CrashNoteCleared(cleared));
                }
                // "Allow notifications" in the settings: asked now, inside the key or
                // the tap that chose it.
                OsRequest::RequestNotificationPermission => {
                    let weak = Rc::downgrade(self);
                    dom::ask_notifications(move |permission| {
                        run_from(&weak, Work::NotificationPermission(permission));
                    });
                }
                // "Notifications when closed": also asked inside the key or the tap that
                // switched it on, where notifications are not allowed yet.
                OsRequest::PushSubscribe { request, key } => {
                    push_dom::subscribe(self, request, key);
                }
                OsRequest::PushUnsubscribe { request } => push_dom::unsubscribe(self, request),
                // Hidden `<input type="file">`, opened inside this gesture (`accept="image/*"`
                // for pictures only, `multiple`); chosen files come back via `Work::Files`.
                OsRequest::PickFiles {
                    images_only,
                    multiple,
                } => self.files.pick(images_only, multiple, self.file_place()),
                // A `Blob` of the content with its type, an `<a download>` with the already
                // cleaned name, clicked now and its object URL revoked after a delay.
                OsRequest::Download {
                    name,
                    mime,
                    content,
                } => {
                    files_dom::download(&name, &mime, content);
                }
                // The recovery key's file: its text is wiped here once the `Blob` has it
                // (the browser's own copy is beyond reach).
                OsRequest::DownloadSecret { name, text } => {
                    files_dom::download_text(&name, &text);
                }
                OsRequest::EstimateStorage { generation } => {
                    let weak = Rc::downgrade(self);
                    wasm_bindgen_futures::spawn_local(async move {
                        let estimate = dom::storage_estimate().await;
                        run_from(
                            &weak,
                            Work::StorageEstimate {
                                generation,
                                estimate,
                            },
                        );
                    });
                }
                // Composer menu "Paste" fallback on mobile: read plain text inside the
                // user's tap gesture via `navigator.clipboard.readText()`.
                OsRequest::ReadClipboard { id } => {
                    let weak_ok = Rc::downgrade(self);
                    let weak_err = Rc::downgrade(self);
                    dom::read_clipboard(
                        move |text| {
                            run_from(&weak_ok, Work::ClipboardPaste { id, text });
                        },
                        move || {
                            run_from(&weak_err, Work::PasteFailed { id });
                        },
                    );
                }
                OsRequest::DecodeImage {
                    id,
                    bytes,
                    mime,
                    original,
                    target,
                    anim_id,
                } => {
                    if let Ok(mut queue) = self.decode_queue.try_borrow_mut() {
                        queue.enqueue(bitmaps::DecodeJob {
                            id,
                            bytes,
                            mime,
                            original,
                            target,
                            anim_id,
                        });
                    }
                    self.pump_decode_queue();
                }
                OsRequest::StoreAnimBlob {
                    anim_id,
                    bytes,
                    mime,
                } => {
                    let byte_len = bytes.len();
                    let blob = bitmaps::make_blob(&bytes, mime);
                    drop(bytes);
                    match blob {
                        Ok(blob) => self.keep_anim_blob(anim_id, blob, byte_len),
                        Err(_) => self.run(Work::BrowserAnimNoRoom(anim_id)),
                    }
                    self.grid_draw_needed.set(true);
                    self.ask_frame();
                }
                OsRequest::DownscaleAvatar {
                    id,
                    bytes,
                    mime,
                    original,
                    crop,
                } => {
                    // Check queue capacity BEFORE allocating a JS Blob so refused overflow
                    // jobs drop wasm bytes without creating Blob garbage, and answer
                    // overflow/contention with `AvatarScaleError::RetryLater` so the avatar
                    // retries with backoff instead of staying Failed for the session.
                    let byte_len = bytes.len();
                    let is_pending = |job_id: u64| {
                        self.app
                            .try_borrow()
                            .is_ok_and(|app| app.has_pending_avatar_rescale(job_id))
                    };
                    let mut bytes = Some(bytes);
                    let enqueue_res =
                        if let Ok(mut queue) = self.avatar_downscale_queue.try_borrow_mut() {
                            bitmaps::enqueue_avatar_job(
                                &mut queue,
                                id,
                                byte_len,
                                original,
                                crop,
                                is_pending,
                                || {
                                    let raw = bytes.take()?;
                                    let blob = bitmaps::make_blob(&raw, mime).ok();
                                    drop(raw);
                                    blob
                                },
                            )
                        } else {
                            Err(matrix_rat_engine::engine::AvatarScaleError::RetryLater)
                        };
                    drop(bytes);
                    if let Err(err) = enqueue_res {
                        self.run(Work::BrowserAvatarScaled {
                            id,
                            result: Err(err),
                        });
                    }
                    self.pump_avatar_downscale_queue();
                }
                OsRequest::SampleBitmapRgba { id, max } => {
                    let sampled = self
                        .bitmaps
                        .try_borrow_mut()
                        .ok()
                        .and_then(|mut store| store.sample_rgba(id, max));
                    self.run(Work::BrowserImageRgba { id, sampled });
                }
                OsRequest::ReleaseImages(ids) => {
                    if let Ok(mut queue) = self.decode_queue.try_borrow_mut() {
                        queue.cancel(&ids);
                    }
                    if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
                        pictures.release_ids(&ids);
                    }
                    if let Ok(mut store) = self.bitmaps.try_borrow_mut() {
                        store.release(&ids);
                    }
                }
                // A sound is to start: the element is readied now, inside the key or the
                // tap that started it (an iPhone lets it play only so), before its
                // bytes come.
                OsRequest::UnlockAudio { voice } => {
                    let video_active = self.video_active();
                    if let Some(update) =
                        self.audio().and_then(|out| out.unlock(voice, video_active))
                    {
                        self.run(Work::Audio(update));
                    }
                }
                // The sound readied for will not come: the element lets its silent clip
                // go (not on the clip's own end, which comes before slow bytes do).
                OsRequest::ReleaseAudio => {
                    let video_active = self.video_active();
                    if let Some(out) = self.audio() {
                        out.release(video_active);
                    }
                }
                OsRequest::PlayAudio {
                    id,
                    bytes,
                    mime,
                    voice,
                    speed,
                } => {
                    let update = match self.audio() {
                        Some(out) => out.play(self, id, bytes, mime, voice, true, speed),
                        None => Some(PlayerUpdate {
                            id,
                            event: PlayerEvent::Ended(AudioEnd::Failed),
                        }),
                    };
                    if let Some(update) = update {
                        self.run(Work::Audio(update));
                    }
                }
                OsRequest::PlayVoicePreview {
                    id,
                    bytes,
                    mime,
                    speed,
                } => {
                    let update = match self.audio() {
                        Some(out) => out.play(self, id, bytes, mime, true, false, speed),
                        None => Some(PlayerUpdate {
                            id,
                            event: PlayerEvent::Ended(AudioEnd::Failed),
                        }),
                    };
                    if let Some(update) = update {
                        self.run(Work::Audio(update));
                    }
                }
                OsRequest::AudioControl { id, control } => {
                    let update = self.audio().and_then(|out| out.control(self, id, control));
                    if let Some(update) = update {
                        self.run(Work::Audio(update));
                    }
                }
                OsRequest::UnlockVideo => {
                    if let Some(out) = self.video() {
                        out.unlock();
                    }
                }
                OsRequest::ReleaseVideo => {
                    if let Some(out) = self.video() {
                        out.release(self.audio_active());
                    }
                }
                OsRequest::PlayVideo {
                    id,
                    content,
                    mime,
                    gif_loop,
                } => {
                    let update = match self.video() {
                        Some(out) => out.play(self, id, content, mime, gif_loop),
                        None => Some(VideoUpdate {
                            id,
                            event: VideoEvent::Unsupported,
                        }),
                    };
                    if let Some(update) = update {
                        self.run(Work::Video(update));
                    }
                }
                OsRequest::DownloadVideo { name } => {
                    if let Some(out) = self.video() {
                        out.download_active(&name);
                    }
                }
                OsRequest::CloseVideo => {
                    if let Some(out) = self.video() {
                        out.close(false, self.audio_active());
                    }
                }
                OsRequest::StartRecording { id, limits } => {
                    if let Some(update) = self.voice.start(self, id, limits) {
                        self.run(Work::Recording(update));
                    }
                }
                OsRequest::RecordControl { id, control } => {
                    self.voice.control(self, id, control);
                }
            }
        }
        if let Some(ready) = effects.notices {
            notify_dom::deliver(self, ready);
        }
        let changed = self.last_open_room.try_borrow_mut().is_ok_and(|mut prev| {
            let changed = *prev != effects.open_room;
            if changed {
                prev.clone_from(&effects.open_room);
            }
            changed
        });
        if changed {
            // A reload opens it again. No room any more (the chat closed, logged out):
            // forgotten. Before the first list there is no change, so it stays.
            if !self.demo {
                match &effects.open_room {
                    Some(room_id) => {
                        dom::session_set(OPEN_ROOM_KEY, room_id);
                    }
                    None => dom::session_remove(OPEN_ROOM_KEY),
                }
            }
            if let Some(room_id) = effects.open_room {
                notify_dom::close_room_notifications(self, &room_id);
            }
        }
        if let Some(text) = effects.copy {
            let weak = Rc::downgrade(self);
            dom::copy(&text, move || {
                run_from(&weak, Work::CopyFailed);
            });
        }
        if let Some(title) = effects.title {
            dom::set_title(&title);
        }
        if effects.quit {
            self.close();
        }
    }

    /// The app quit (Quit is not offered in the browser; if it comes anyway): the worker
    /// is told to stop, and the page says how to start again.
    fn close(&self) {
        self.end_well("Closed. Reload to start again.", false);
    }

    fn stop(&self, text: &str) {
        self.stop_inner(text, false, true);
    }

    /// Stops a page that did nothing wrong (taken over or closed): what a task left over
    /// does from here on is no crash of the page's (`start::note_ended_well`).
    fn end_well(&self, text: &str, abandon: bool) {
        if self.stop_inner(text, abandon, true) {
            crate::start::note_ended_well();
        }
    }

    /// Returns whether this call stopped the page: `false` where it had stopped before.
    fn stop_inner(&self, text: &str, abandon: bool, show_overlay: bool) -> bool {
        if abandon {
            self.arm_write_fence();
        }
        if self.closed.replace(true) {
            return false;
        }
        dom::unregister_crash_stop();
        if show_overlay {
            dom::mark_clean_stopped();
        }
        self.disable_overlay_history();
        if let Some(id) = self.raf_id.take()
            && let Some(window) = dom::window()
        {
            let _ = window.cancel_animation_frame(id);
        }
        self.frame_asked.set(false);
        self.grid_draw_needed.set(false);
        self.viewer_repaint_pending.set(false);
        self.cancel_glide();
        service_worker::set_listener(None);
        dom::show_bar(true);
        self.pointer_held.set(false);
        self.reset_hover_cursor();
        self.cached_grid.set(None);
        dom::sync_grid_cursor(&mut self.cursor_el.borrow_mut(), None);
        self.dpr_watch.clear();
        self.lifecycle_watch.clear();
        self.motion_watch.clear();
        if let Ok(mut notify_dom) = self.notify_dom.try_borrow_mut() {
            notify_dom.clear();
        }
        notify_dom::detach_shell();
        self.let_go_of_session();
        // What a page that stops does otherwise than one where only the session ends
        // (`on_session_ended`): no login follows here. So the sound and video elements go,
        // too (the off-DOM `AudioOut` unregisters itself from crash teardown on drop), and
        // the text field is emptied, for no form is drawn over it any more. What was being
        // written stays where `written` keeps it: the stopped page offers to copy it. The
        // notifications of the service worker stay on the screen, and the tab still knows its
        // room: whoever was logged in still is, and a reload goes on there.
        if let Ok(mut slot) = self.audio.try_borrow_mut()
            && let Some(out) = slot.take()
        {
            let _ = out.close(false);
            drop(out);
        }
        self.close_video(true);
        self.field.clear_on_stop();
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.set_key_bar_latch(ModifierLatch::default());
            if abandon {
                app.abandon_worker();
            } else {
                app.shut_down_worker();
            }
        }
        // Also if the app was busy: the worker ends all the same.
        if let Some(worker) = &self.worker {
            if abandon {
                worker.abandon();
            } else {
                worker.shut_down();
            }
        }
        if show_overlay {
            dom::show_stopped(text);
        }
        // Nothing is sent any more: the update prompt does not wait for it.
        service_worker::on_stopped();
        true
    }

    /// Waits until the worker has ended and let go of the stores.
    pub(crate) async fn worker_stopped(&self) {
        if let Some(worker) = self.worker.clone() {
            worker.stopped().await;
        }
    }

    /// The 250 ms beat (`App::on_tick`), missed beats dropped, as the terminal's. Each
    /// beat also checks the visual viewport against the pin written last, for a change no
    /// event told of ([`Self::recheck_viewport`]).
    fn beat(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            let mut tick = interval(Duration::from_millis(250));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if !run_from(&weak, Work::Tick) {
                    return;
                }
                if let Some(shell) = weak.upgrade() {
                    shell.recheck_viewport();
                }
            }
        });
    }

    /// A timer for a search's debounce deadline, unless one waits for it or an earlier
    /// one already (as the terminal's `wait_deadline`). Each search checks its own
    /// deadline when it fires, so a timer that came too early does nothing.
    fn arm(self: &Rc<Self>, deadline: Instant) {
        if self.armed.get().is_some_and(|armed| armed <= deadline) {
            return;
        }
        self.armed.set(Some(deadline));
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            sleep_until(deadline).await;
            if let Some(shell) = weak.upgrade()
                && shell.armed.get() == Some(deadline)
            {
                shell.armed.set(None);
            }
            run_from(&weak, Work::Deadlines);
        });
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        service_worker::set_listener(None);
    }
}

/// Runs `work` on the shell, if it is still there and going; whether it is.
pub(crate) fn run_from(shell: &Weak<Shell>, work: Work) -> bool {
    let Some(shell) = shell.upgrade() else {
        return false;
    };
    if shell.stopped() {
        return false;
    }
    shell.run(work);
    true
}
