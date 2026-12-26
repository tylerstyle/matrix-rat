//! The loop: one thread, no runtime of our own (docs/WEB-PHASE-2.md §2, "The loop").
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

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_rat_engine::engine::{
    App, AudioEnd, BROWSER_SEND_LIMIT, ColorScheme, CursorHint, EmojiCategory, FilePlace,
    HeldEvents, InputEvent, Instant, KeyCode, KeyEvent, KeyModifiers, LineKind,
    MAX_SYNTAX_PACK_BYTES, MatrixEvent, MatrixHandle, MissedTickBehavior, NothingHere,
    NotificationFailure, NotificationPermission, OsRequest, PageColors, Paths, Picked, PictureKind,
    Platform, PlayerEvent, PlayerUpdate, PushSubscribeFailure, PushSubscription, ReadyNotices,
    RecordUpdate, ReloadLoses, SecretStoreMode, Storage, StorageEstimate, SyncStatus, TextKind,
    UpdateBanner, VideoEvent, VideoUpdate, WorkerOptions, Zeroizing, browser_login_offered, draw,
    install_syntaxes, interval, set_browser_write_fenced, sleep_until, spawn_with, yield_turn,
};
use ratzilla::CellSized;
use ratzilla::DomBackend;
use ratzilla::ratatui::Terminal;
use ratzilla::ratatui::backend::{Backend, ClearType, WindowSize};
use ratzilla::ratatui::buffer::Cell as BufferCell;
use ratzilla::ratatui::layout::{Position, Size};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, HtmlElement};

/// Wide-span tracking state for one cell of ratzilla's DOM grid.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WideState {
    None,
    /// True width-2 glyph (`mr-wide` on `x`, `mr-wide-tail` on `x + 1`).
    Wide,
    /// Single-width pictograph (`🖼`) followed by `" "` (`mr-wide` on `x`, `mr-wide-tail` on `x + 1`).
    PictographOverSpace,
    /// Single-width pictograph (`🖼`) not followed by `" "` (stays 1 cell wide).
    PictographSingle,
}

impl WideState {
    const fn is_marked(self) -> bool {
        matches!(self, Self::Wide | Self::PictographOverSpace)
    }
}

/// Wraps ratzilla's [`DomBackend`] to track ratatui's cursor visibility/position and to
/// mark wide cells (`mr-wide` / `mr-wide-tail`) for exact pixel column geometry.
///
/// Ratzilla's `DomBackend` defaults to `CursorShape::SteadyBlock`, whose DOM styling emits
/// `text-decoration: none` (invisible) and leaves `cursor_position` populated on
/// `hide_cursor()`. Tracking `show_cursor`/`hide_cursor`/`set_cursor_position` here lets
/// [`Shell`] mark the exact cursor cell with the `mr-cursor` CSS class after each draw.
struct GridBackend {
    inner: DomBackend,
    cursor: Option<Position>,
    cursor_visible: bool,
    grid_size: Size,
    wide: Vec<WideState>,
    pending_wide: Vec<(u16, u16, viewport::CellSpanKind, bool)>,
}

impl GridBackend {
    fn new(inner: DomBackend) -> Self {
        Self {
            inner,
            cursor: None,
            cursor_visible: false,
            grid_size: Size::new(0, 0),
            wide: Vec::new(),
            pending_wide: Vec::new(),
        }
    }

    fn visible_cursor(&self) -> Option<(u16, u16)> {
        self.cursor_visible
            .then_some(self.cursor)
            .flatten()
            .map(|pos| (pos.x, pos.y))
    }

    fn visible_cursor_element(&self) -> Option<&HtmlElement> {
        let (x, y) = self.visible_cursor()?;
        self.inner.cell_element(x, y)
    }

    fn cell_size_css_px(&self) -> (f32, f32) {
        self.inner.cell_size_css_px()
    }

    fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
        self.inner.set_default_colors(fg, bg);
    }

    fn set_wide_classes(inner: &DomBackend, x: u16, y: u16, width: u16, marked: bool) {
        if let Some(span) = inner.cell_element(x, y) {
            let classes = span.class_list();
            if marked {
                let _ = classes.add_1("mr-wide");
            } else {
                let _ = classes.remove_1("mr-wide");
            }
        }
        if x + 1 < width
            && let Some(tail) = inner.cell_element(x + 1, y)
        {
            let classes = tail.class_list();
            if marked {
                let _ = classes.add_1("mr-wide-tail");
            } else {
                let _ = classes.remove_1("mr-wide-tail");
            }
        }
    }

    fn sync_wide_cells(&mut self) {
        let Ok(size) = self.inner.size() else {
            return;
        };
        let width = usize::from(size.width);
        let total = width.saturating_mul(usize::from(size.height));
        if self.grid_size != size {
            self.grid_size = size;
            self.wide.clear();
            self.wide.resize(total, WideState::None);
        }
        if width == 0 || self.pending_wide.is_empty() {
            return;
        }
        let needs_dom = self.pending_wide.iter().any(|&(x, y, kind, _)| {
            let idx = usize::from(y) * width + usize::from(x);
            kind != viewport::CellSpanKind::Normal
                || self.wide.get(idx).copied().unwrap_or(WideState::None) != WideState::None
                || (x > 0
                    && matches!(
                        self.wide.get(idx - 1).copied().unwrap_or(WideState::None),
                        WideState::PictographOverSpace | WideState::PictographSingle
                    ))
        });
        if !needs_dom {
            return;
        }
        for &(x, y, kind, is_space) in &self.pending_wide {
            let idx = usize::from(y) * width + usize::from(x);
            if idx >= self.wide.len() {
                continue;
            }
            let prev = self.wide[idx];
            let next = match kind {
                viewport::CellSpanKind::Normal => WideState::None,
                viewport::CellSpanKind::Wide => {
                    if x + 1 < size.width {
                        WideState::Wide
                    } else {
                        WideState::None
                    }
                }
                viewport::CellSpanKind::WideOverSpace => {
                    if x + 1 < size.width
                        && self
                            .inner
                            .cell_element(x + 1, y)
                            .and_then(|el| el.text_content())
                            .as_deref()
                            == Some(" ")
                    {
                        WideState::PictographOverSpace
                    } else {
                        WideState::PictographSingle
                    }
                }
            };
            if next.is_marked() != prev.is_marked() {
                Self::set_wide_classes(&self.inner, x, y, size.width, next.is_marked());
            }
            self.wide[idx] = next;

            // If a cell immediately to the right of a single-width pictograph changed
            // between `" "` and non-space, update that pictograph's 2-cell span too.
            if x > 0 {
                let left_prev = self.wide[idx - 1];
                if matches!(
                    left_prev,
                    WideState::PictographOverSpace | WideState::PictographSingle
                ) {
                    let left_next = if is_space {
                        WideState::PictographOverSpace
                    } else {
                        WideState::PictographSingle
                    };
                    if left_next.is_marked() != left_prev.is_marked() {
                        Self::set_wide_classes(
                            &self.inner,
                            x - 1,
                            y,
                            size.width,
                            left_next.is_marked(),
                        );
                        self.wide[idx - 1] = left_next;
                    }
                }
            }
        }
    }
}

impl Backend for GridBackend {
    type Error = <DomBackend as Backend>::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a BufferCell)>,
    {
        let Self {
            inner,
            pending_wide,
            ..
        } = self;
        pending_wide.clear();
        let inspected = content.inspect(|&(x, y, cell)| {
            let sym = cell.symbol();
            pending_wide.push((x, y, viewport::cell_span_kind(sym), sym == " "));
        });
        inner.draw(inspected)?;
        self.sync_wide_cells();
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor_visible = false;
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor_visible = true;
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        Ok(self.cursor.unwrap_or_default())
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        let pos = position.into();
        self.cursor = Some(pos);
        self.inner.set_cursor_position(pos)
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.cursor = None;
        self.cursor_visible = false;
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

use crate::field::{self, BeforeInputAction, FieldKeyAction, GestureFocus, SelectedStep};
use crate::keybar::{self, BarKey, KeyBarMode, ModifierLatch};
use crate::keys::KeyDown;
use crate::notify::{DeliveryState, FallbackNote, NoticeClick};
use crate::storage::{BrowserStorage, LocalStore, MemoryStore};
use crate::typing::{self, Step, Wanted};
use crate::{
    audio_dom, avatars_dom, backdrop_dom, bitmaps, dom, emoji_dom, field_dom, files_dom, jumbo_dom,
    listen, notify, notify_dom, page, pictures_dom, pointer, push, push_dom, service_worker,
    video_dom, viewport, voice_dom,
};

/// The module stopped: a panic ran its hook (the module runs no more after it, but a
/// listener of the page may still call in). Nothing is done after it.
pub(crate) static STOPPED: AtomicBool = AtomicBool::new(false);

/// Something that happened, for the app.
pub(crate) enum Work {
    Input(InputEvent),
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
    /// The Matrix worker said something.
    Matrix(MatrixEvent),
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
    /// An active avatar `<img>` fired its `load` event: reset any retry backoff (`M2`).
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
    /// `pagehide`). The browser relies on IndexedDB via the live worker and keeps no
    /// separate `pending-drafts.json` / `localStorage` offline-drafts file on worker stop.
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

/// The open room's ID in `sessionStorage`: this tab's alone, gone with it.
const OPEN_ROOM_KEY: &str = "mr.open_room";
/// When this tab loaded itself again after a refused write, there too (`loadAgainWithin` in
/// `tools/post_build.py`).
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

type DefaultCellColors = ((u8, u8, u8), (u8, u8, u8));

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
    /// Hardware-keyboard observation state for coarse-pointer composer Enter handling.
    hardware_keyboard: Cell<field::HardwareKeyboard>,
    /// Whether this shell runs the `?demo` room instead of a real Matrix session.
    demo: bool,
    /// The app quit: the page shows so, and nothing more is done.
    closed: Cell<bool>,
    /// The store refused a draft after the page had stopped, when the app hears of nothing.
    draft_refused: Rc<Cell<bool>>,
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
    /// Decoded `ImageBitmap` store for browser message pictures (`OsRequest::DecodeImage`).
    bitmaps: RefCell<bitmaps::BitmapStore>,
    /// Bounded concurrent `createImageBitmap` queue (max 2 concurrent decodes).
    decode_queue: RefCell<bitmaps::DecodeQueue>,
    /// Strict concurrency-1 queue for browser avatar downscales / animation freezes (`H1`).
    avatar_downscale_queue: RefCell<bitmaps::AvatarDownscaleQueue<web_sys::Blob>>,
    /// `matchMedia("(resolution: <dpr>dppx)")` watcher for DPR-only changes.
    dpr_watch: listen::DprWatch,
    /// Page Lifecycle `"freeze"` / `"resume"` listeners with `Drop` cleanup (`A1-8`, `A1-9`).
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

fn failed(kind: &'static str, worker: Option<&MatrixHandle>) -> Failed {
    if let Some(worker) = worker {
        worker.shut_down();
    }
    (kind, worker.cloned())
}

impl Shell {
    /// Builds the app (on the demo's data with `demo`, else with the Matrix worker and
    /// its session), the grid in `#term` and the listeners, and starts the beat and the
    /// first frame.
    pub(crate) fn start(demo: bool) -> Result<Rc<Self>, Failed> {
        let storage: Box<dyn Storage> = match LocalStore::of_page() {
            Some(local) => Box::new(BrowserStorage::new(local)),
            None => {
                dom::log_kind("no storage in this browser: nothing is kept after the page");
                Box::new(BrowserStorage::new(MemoryStore::default()))
            }
        };
        let mut page_note: Option<&'static str> = None;
        // Settings that cannot be read are set aside, and the page starts with the
        // defaults (crate::storage::load_config).
        let (config, config_note) = crate::storage::load_config(storage.as_ref(), demo);
        if let Some(note) = config_note {
            dom::log_kind("the stored settings could not be read: the defaults are used");
            dom::set_text("bar-note", note);
            page_note = Some(note);
        }
        // The worker and its session (matrix::auth::browser): the stores in IndexedDB,
        // the session in the storage. The browser has no folders: the paths are empty,
        // and nothing of the worker's reads them here.
        let (matrix, events) = if demo {
            (None, None)
        } else {
            let paths = Paths {
                config_dir: PathBuf::new(),
                data_dir: PathBuf::new(),
                log_dir: PathBuf::new(),
                runtime_dir: PathBuf::new(),
                profile: "browser".to_owned(),
            };
            // As the terminal's: the back-pagination queue always, the search history
            // as the setting says. The passphrase's place is the browser's own.
            let options = WorkerOptions::app(SecretStoreMode::default(), config.search_history);
            dom::arm_db_gate();
            let (handle, events) = spawn_with(paths, options);
            (Some(handle), Some(events))
        };
        // The browser's probes find nothing to run, as the engine's `NothingHere`: no
        // player, recorder, editor, programs or desktop. A type of the shell's own
        // could not be one: `Probes` names the engine's own types.
        let worker = matrix.clone();
        let scheme = dom::color_scheme();
        let mut app = App::new_in_scheme(&config, storage, Box::new(NothingHere), matrix, scheme);
        // The browser: once, before the first event. It hides what the browser cannot
        // do (Quit, Suspend, the editor, the players, search everywhere, …) and the
        // settings that mean nothing here, and words the rest for it.
        app.set_platform(Platform::Browser);
        // What the browser says about notifications, asked of nobody: only a tap on
        // "Allow notifications" asks.
        app.on_notification_permission(dom::notification_permission());
        // And what it can do for notifications while the app is closed.
        app.set_push_support(push_dom::support(), &push_dom::language());
        // The browser reports Shift-Enter and every modifier.
        app.set_keyboard_enhanced(true);
        app.set_preview_commit(dom::meta("preview").as_deref());
        if let Some(note) = page_note {
            app.set_page_note(Some(note));
        }
        if demo {
            // The demo, as `matrix-rat --demo`: nothing it changes is written (the
            // configuration and the saved messages are not stored).
            app.add_demo_space();
        } else {
            app.set_config_stored(true);
            if let Some(room_id) = dom::session_get(OPEN_ROOM_KEY) {
                app.set_reopen_room(room_id);
            }
            // Read when a session is up: whose list it is must be known first.
            app.set_saved_stored(true);
            let (crash_note, remove_corrupt) = page::classify_stored_crash_note(dom::local_get(
                matrix_rat_engine::engine::crash::STORAGE_KEY,
            ));
            if remove_corrupt {
                let _ = dom::local_remove(matrix_rat_engine::engine::crash::STORAGE_KEY);
            }
            app.set_crash_note(crash_note);
            // Not on a page on plain http elsewhere than this machine: the login
            // screen says so.
            app.set_browser_login_offered(browser_login_offered());
            // A tap on a push's notification opened this page: its room opens once the
            // rooms are there. The address names it only by its tag, keyed with this
            // session's key; it leaves the address at once.
            if let Some(tag) = push::notice_in_hash(&dom::hash()) {
                dom::clean_hash();
                if let Some(key) = notify_dom::existing_notice_key() {
                    app.set_startup_room(Box::new(move |room_id| {
                        notify::room_tag(&key, room_id) == tag
                    }));
                }
            }
            // Step 18: notes (`keep_notes_stored`) have nothing to keep in the browser
            // until its notifications and recordings come.
        }

        let coarse = dom::coarse_pointer();
        let modality = field::PointerModality::new(coarse);
        let keybar_mode = KeyBarMode::parse(dom::local_get(keybar::STORAGE_KEY).as_deref());
        let bar_visible = keybar_mode.visible(coarse);
        app.set_coarse_pointer(coarse);
        app.set_key_bar(bar_visible);
        app.set_picture_animations(true);
        app.set_browser_animation_limit(bitmaps::browser_anim_file_limit(coarse));
        app.set_reduced_motion(dom::prefers_reduced_motion());
        let mut initial_bitmaps = bitmaps::BitmapStore::default();
        let _ = initial_bitmaps.set_anim_limits(coarse);
        let field = field_dom::TextField::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        field.update_visibility(modality, keybar_mode == KeyBarMode::Never);
        // Pin `body` to `visualViewport` and apply initial `--mr-font-size` BEFORE
        // `DomBackend::new_by_id("term")`, so ratzilla measures `#term` at the right
        // visual-viewport, font size, and text-field height on startup and on every resize
        // (docs/WEB-PHASE-2.md §3).
        let initial_text_size = app.text_size();
        dom::apply_text_size(initial_text_size);
        let viewport_watch =
            listen::install_viewport().map_err(|kind| failed(kind, worker.as_ref()))?;
        dom::show_bar(false);

        let backend = DomBackend::new_by_id("term")
            .map_err(|_| failed("the grid could not be made", worker.as_ref()))?;
        let initial_cell = backend.cell_size_css_px();
        dom::sync_grid_metrics(initial_cell.0, initial_cell.1);
        app.set_browser_metrics(
            initial_cell.0,
            initial_cell.1,
            dom::device_pixel_ratio(),
            dom::viewport_css_px(),
        );
        let terminal = Terminal::new(GridBackend::new(backend))
            .map_err(|_| failed("the grid could not be made", worker.as_ref()))?;
        let files = files_dom::Files::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let avatars =
            avatars_dom::AvatarLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let backdrop =
            backdrop_dom::BackdropLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let jumbo = jumbo_dom::JumboLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let pictures =
            pictures_dom::PictureLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let mut initial_hw = field::HardwareKeyboard::default();
        if let Some(viewport) = dom::window().and_then(|w| w.visual_viewport()) {
            let m = dom::visual_viewport_metrics(&viewport);
            initial_hw.observe_viewport(m.width, m.height, m.scale);
        }
        let initial_room_id = app.open_room_id().map(str::to_owned);
        // The page plays voice and audio messages itself, the kinds its element says.
        let audio = audio_dom::AudioOut::new();
        match &audio {
            Some(out) => app.set_audio_formats(out.formats()),
            None => dom::log_kind("no audio element in this browser: sounds are not played"),
        }
        // The page plays video messages in its static `#video-overlay` `<video>` element.
        let video = video_dom::VideoOut::new();
        match &video {
            Some(out) => app.set_video_formats(out.formats()),
            None => dom::log_kind("no video element in this page: videos are not played"),
        }
        let emoji = emoji_dom::EmojiOverlay::new();
        // Feature probe only: never calls `getUserMedia`.
        app.set_voice_recording_supported(voice_dom::is_supported());
        let shell = Rc::new(Self {
            app: RefCell::new(app),
            terminal: RefCell::new(terminal),
            cursor_el: RefCell::new(None),
            cell_metrics: Cell::new(Some(initial_cell)),
            cached_grid: Cell::new(None),
            field_place: Cell::new(None),
            last_cursor: Cell::new(CursorHint::Default),
            last_hover_cell: Cell::new(None),
            pointer_held: Cell::new(false),
            queue: RefCell::new(VecDeque::new()),
            busy: Cell::new(false),
            frame_asked: Cell::new(false),
            raf_id: Cell::new(None),
            use_close_watcher: dom::has_close_watcher(),
            close_watcher: RefCell::new(None),
            close_watcher_seq: Cell::new(0),
            close_watcher_failed: Cell::new(false),
            overlay_history: Cell::new(page::OverlayHistory::default()),
            grid_draw_needed: Cell::new(false),
            viewer_repaint_pending: Cell::new(false),
            on_frame: OnceCell::new(),
            told: Cell::new(None),
            title_on: Cell::new(false),
            theme_rev: Cell::new(None),
            color_scheme: Cell::new(scheme),
            scheme_changed: Cell::new(false),
            default_colors: Cell::new(((255, 255, 255), (0, 0, 0))),
            armed: Cell::new(None),
            keybar_mode,
            pointer_modality: Cell::new(modality),
            hardware_keyboard: Cell::new(initial_hw),
            demo,
            closed: Cell::new(false),
            draft_refused: Rc::default(),
            by_itself: Cell::new(true),
            storage_kept: Cell::new(false),
            worker,
            files,
            notify: RefCell::new(DeliveryState::default()),
            notify_dom: RefCell::new(notify_dom::NotifyDom::default()),
            last_open_room: RefCell::new(None),
            last_room_id: RefCell::new(initial_room_id),
            field,
            avatars: RefCell::new(avatars),
            backdrop: RefCell::new(backdrop),
            jumbo: RefCell::new(jumbo),
            pictures: RefCell::new(pictures),
            viewer_open: Cell::new(false),
            last_viewer_id: Cell::new(None),
            last_viewer_gen: Cell::new(None),
            viewer_zoom: RefCell::new(pointer::ViewerZoom::default()),
            text_size: Cell::new(initial_text_size),
            glide: RefCell::new(pointer::ScrollGlide::default()),
            bitmaps: RefCell::new(initial_bitmaps),
            decode_queue: RefCell::new(bitmaps::DecodeQueue::default()),
            avatar_downscale_queue: RefCell::new(bitmaps::AvatarDownscaleQueue::default()),
            dpr_watch: listen::DprWatch::default(),
            lifecycle_watch: listen::LifecycleWatch::default(),
            motion_watch: listen::MotionWatch::default(),
            document_hidden: Cell::new(dom::document_hidden()),
            window_focused: Cell::new(dom::has_document_focus()),
            viewport_watch,
            badge: Cell::new(page::BadgeSync::default()),
            sync_nudge: Cell::new(page::SyncNudgeGate::default()),
            audio: RefCell::new(audio.map(Rc::new)),
            video,
            video_interactive: Cell::new(false),
            emoji,
            voice: voice_dom::VoiceRecorder::default(),
            syntaxes_state: Cell::new(page::SyntaxFetchState::Idle),
        });
        shell.sync_theme();
        shell.sync_field(GestureFocus::None, true);
        {
            let weak_load = Rc::downgrade(&shell);
            let weak_err = Rc::downgrade(&shell);
            let mut avatars = shell.avatars.borrow_mut();
            avatars.set_on_load(Rc::new(move |id| {
                run_from(&weak_load, Work::AvatarImageLoaded(id));
            }));
            avatars.set_on_error(Rc::new(move |id| {
                run_from(&weak_err, Work::AvatarImageFailed(id));
            }));
        }
        {
            let weak_anim_err = Rc::downgrade(&shell);
            shell
                .pictures
                .borrow_mut()
                .set_on_anim_error(Rc::new(move |anim_id| {
                    run_from(&weak_anim_err, Work::AnimLoadFailed(anim_id));
                }));
        }
        let weak = Rc::downgrade(&shell);
        let _ = shell.on_frame.set(Closure::new(move |now_ms: f64| {
            if let Some(shell) = weak.upgrade() {
                shell.frame(now_ms);
            }
        }));
        if let Err(kind) = listen::install(&shell) {
            // The listeners installed already hold it, and do nothing more.
            shell.closed.set(true);
            return Err(failed(kind, shell.worker.as_ref()));
        }
        if let Err(kind) = shell.lifecycle_watch.install(&shell) {
            shell.closed.set(true);
            return Err(failed(kind, shell.worker.as_ref()));
        }
        if let Err(kind) = shell.motion_watch.install(&shell) {
            shell.closed.set(true);
            return Err(failed(kind, shell.worker.as_ref()));
        }
        audio_dom::AudioOut::install(&shell);
        video_dom::VideoOut::install(&shell);
        emoji_dom::EmojiOverlay::install(&shell);
        if shell.audio().is_some() || shell.video().is_some() {
            shell.install_media_session();
        }
        if let Some(mut events) = events {
            // Drain worker bursts through snapshot coalescing (`HeldEvents`) under a tight
            // per-turn event/time budget, yielding between slices without holding `busy`
            // across `.await` so rAF and user taps never starve.
            let weak = Rc::downgrade(&shell);
            let draft_refused = shell.draft_refused.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let mut held = HeldEvents::default();
                loop {
                    if held.is_empty() {
                        let Some(first) = events.recv().await else {
                            if let Some(shell) = weak.upgrade()
                                && !shell.stopped()
                            {
                                shell.stop("matrix-rat stopped unexpectedly.");
                            }
                            return;
                        };
                        held.push(first);
                    }
                    let mut pulled = 0;
                    while pulled < page::MATRIX_DRAIN_MAX {
                        match events.try_recv() {
                            Ok(event) => {
                                held.push(event);
                                pulled += 1;
                            }
                            Err(_) => break,
                        }
                    }
                    let Some(shell) = weak.upgrade() else {
                        return;
                    };
                    let runs = shell.run_matrix_batch(&mut held);
                    drop(shell);
                    if !runs {
                        // The app hears no more. Whether the store took the last draft still
                        // counts, until the worker has ended (`lock::load_again`).
                        loop {
                            let event = match held.pop() {
                                Some(event) => Some(event),
                                None => events.recv().await,
                            };
                            match event {
                                Some(MatrixEvent::DraftNotSaved { .. }) => draft_refused.set(true),
                                Some(_) => {}
                                None => return,
                            }
                        }
                    }
                    if !held.is_empty() {
                        yield_turn().await;
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&shell);
            let current = service_worker::set_listener(Some(Box::new(move |banner| {
                if let Some(shell) = weak.upgrade() {
                    shell.on_update_prompt(banner);
                }
            })));
            if let Ok(mut app) = shell.app.try_borrow_mut() {
                app.set_update_banner(current);
            }
        }
        shell.beat();
        shell.ask_frame();
        #[cfg(feature = "bench-pictures")]
        crate::bench::register(&shell);
        Ok(shell)
    }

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

    /// Arms `matchMedia("(resolution: <dpr>dppx)")` for the current `devicePixelRatio`.
    pub(crate) fn arm_dpr_watch(self: &Rc<Self>) {
        self.dpr_watch.arm(self);
    }

    /// Called when the one-shot `matchMedia("(resolution: <dpr>dppx)")` listener fires:
    /// marks the listener consumed before re-arming (so an `A -> B -> A` bounce never leaves
    /// a dead listener) and schedules one frame to repaint picture canvases.
    pub(crate) fn on_dpr_media_change(self: &Rc<Self>) {
        self.dpr_watch.on_fired();
        self.on_dpr_change();
    }

    /// Re-arms the DPR media-query watcher for the new `devicePixelRatio` and schedules
    /// one frame so picture canvases repaint at the new density without needing a resize.
    pub(crate) fn on_dpr_change(self: &Rc<Self>) {
        self.dpr_watch.arm(self);
        self.ask_frame();
    }

    /// What leaving the page now would lose (`App::reload_loses`), for the browser's question
    /// (`beforeunload`) and for a page that would load again by itself
    /// ([`Self::reload_by_hand`]) alike. `None` while the app is busy: nobody can tell.
    fn reload_loses(&self) -> Option<ReloadLoses> {
        self.app.try_borrow().ok().map(|app| app.reload_loses())
    }

    /// Leaving the page now would lose something, so the browser asks first (`beforeunload`).
    pub(crate) fn reload_held(&self) -> bool {
        self.reload_loses().is_some_and(ReloadLoses::anything)
    }

    /// Whether nothing more is to be done: the app quit, or the module stopped.
    pub(crate) fn stopped(&self) -> bool {
        self.closed.get() || STOPPED.load(Ordering::Relaxed)
    }

    /// Whether this shell currently owns a live Matrix session (started, not stopped, not
    /// `?demo`, not framed). Used to answer `sw.js`'s `notice-probe`.
    pub(crate) fn owns_session(&self) -> bool {
        !self.demo && !self.stopped() && self.worker.is_some() && !dom::is_framed()
    }

    /// Whether the session is ready to act on a clicked notification (room list arrived,
    /// or on the login screen / logged out).
    pub(crate) fn notice_click_ready(&self) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.notice_click_ready())
    }

    pub(crate) fn files(&self) -> &files_dom::Files {
        &self.files
    }

    pub(crate) fn audio(&self) -> Option<Rc<audio_dom::AudioOut>> {
        self.audio.try_borrow().ok().and_then(|slot| slot.clone())
    }

    pub(crate) fn audio_active(&self) -> bool {
        self.audio().is_some_and(|out| out.has_media_session())
    }

    pub(crate) fn video(&self) -> Option<&video_dom::VideoOut> {
        self.video.as_ref()
    }

    pub(crate) fn emoji(&self) -> Option<&emoji_dom::EmojiOverlay> {
        self.emoji.as_ref()
    }

    pub(crate) fn emoji_interactive(&self) -> bool {
        self.emoji
            .as_ref()
            .is_some_and(emoji_dom::EmojiOverlay::is_picker_open)
    }

    pub(crate) fn emoji_sync_visible_emotes(&self) -> Option<Vec<usize>> {
        let emoji = self.emoji()?;
        let app = self.app.try_borrow().ok()?;
        emoji.sync_visible_emotes(&app, false)
    }

    pub(crate) fn clear_emoji(&self) {
        if let Some(out) = self.emoji() {
            out.clear();
        }
    }

    pub(crate) fn video_active(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(video_dom::VideoOut::has_media_session)
    }

    pub(crate) fn video_interactive(&self) -> bool {
        self.app
            .try_borrow()
            .map_or(self.video_interactive.get(), |app| app.video_interactive())
    }

    pub(crate) fn pause_video(&self) {
        if let Some(out) = self.video() {
            out.pause();
        }
    }

    pub(crate) fn close_video(&self, drop_silent: bool) {
        if let Some(out) = self.video() {
            out.close(drop_silent, self.audio_active());
            out.sync(None, false, 0.0);
        }
        self.video_interactive.set(false);
    }

    /// Closes the DOM video overlay synchronously and clears the engine's video state
    /// (`pagehide` / bfcache) so a subsequent draw or bfcache restore cannot re-open a
    /// dead `<video>` without a `src` or `Blob`.
    pub(crate) fn close_video_and_notify(self: &Rc<Self>, drop_silent: bool) {
        self.close_video(drop_silent);
        self.run(Work::CloseVideo);
    }

    pub(crate) fn voice(&self) -> &voice_dom::VoiceRecorder {
        &self.voice
    }

    /// Cancels any running browser voice recording immediately, releasing microphone
    /// tracks (logout, session end).
    pub(crate) fn cancel_recording(&self) {
        self.voice.cancel();
    }

    /// Cancels any running browser voice recording synchronously and clears the engine's
    /// active take (`pagehide` / bfcache) so restoring the page cannot stick in `Saving`.
    pub(crate) fn cancel_recording_and_notify(self: &Rc<Self>) {
        self.voice.cancel();
        self.run(Work::CancelRecording);
    }

    /// Stops the sound that plays, and lets its `Blob` go (logout, `pagehide`): the app
    /// hears that it stopped. With `close`, the element's silent clip goes too.
    pub(crate) fn stop_audio(self: &Rc<Self>, close: bool) {
        let Some(out) = self.audio() else {
            return;
        };
        let video_active = self.video_active();
        let ended = if close {
            out.close(video_active)
        } else {
            out.stop(video_active)
        };
        if let Some(update) = ended {
            self.run(Work::Audio(update));
        }
    }

    pub(crate) fn notify_fallback_failed(
        &self,
        worker_supported: bool,
        worker_failed: bool,
    ) -> Option<FallbackNote> {
        self.notify
            .try_borrow_mut()
            .ok()?
            .on_fallback_failed(worker_supported, worker_failed)
    }

    pub(crate) fn notify_worker_rejected(&self) -> bool {
        self.notify
            .try_borrow_mut()
            .is_ok_and(|mut state| state.on_worker_rejected())
    }

    pub(crate) fn notify_worker_shown(&self) {
        if let Ok(mut state) = self.notify.try_borrow_mut() {
            state.on_worker_shown();
        }
    }

    pub(crate) fn register_fallback_notification(
        self: &Rc<Self>,
        tag: Option<String>,
        notification: wasm_bindgen::JsValue,
    ) {
        if let Ok(mut dom_state) = self.notify_dom.try_borrow_mut() {
            dom_state.register_fallback(self, tag, notification);
        }
    }

    pub(crate) fn remove_fallback_notification(
        &self,
        tag: Option<&str>,
        target: &wasm_bindgen::JsValue,
    ) {
        if let Ok(mut dom_state) = self.notify_dom.try_borrow_mut() {
            dom_state.remove_fallback(tag, target);
        }
    }

    pub(crate) fn close_fallback_notifications(&self) {
        if let Ok(mut dom_state) = self.notify_dom.try_borrow_mut() {
            dom_state.clear();
        }
    }

    pub(crate) fn take_fallback_notification(&self, tag: &str) -> Option<wasm_bindgen::JsValue> {
        self.notify_dom
            .try_borrow_mut()
            .ok()?
            .take_fallback_for_tag(tag)
    }

    /// Clears browser notifications for whichever room is currently open at the bottom
    /// of its main timeline (not scrolled up, not in a thread view, not covered by an
    /// overlay), and ends its per-room notice cooldown, called when the tab returns to
    /// visibility.
    pub(crate) fn close_open_room_notifications(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let open = self
            .app
            .try_borrow()
            .ok()
            .and_then(|app| app.open_room_at_main_bottom().map(str::to_owned));
        if let Some(room_id) = open {
            if let Ok(mut app) = self.app.try_borrow_mut() {
                app.clear_room_notice_cooldown(&room_id);
            }
            notify_dom::close_room_notifications(self, &room_id);
        }
    }

    pub(crate) fn field(&self) -> &field_dom::TextField {
        &self.field
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy.get()
    }

    /// Whether grid cell `(col, row)` sits on a text input or the composer pane.
    pub(crate) fn is_text_hit(&self, col: u16, row: u16) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.is_text_hit(col, row))
    }

    /// Whether grid cell `(col, row)` sits on a `"Paste text"` button in a password or
    /// recovery modal.
    pub(crate) fn is_paste_text_hit(&self, col: u16, row: u16) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.is_paste_text_hit(col, row))
    }

    /// Whether the text target in focus holds exactly `text` (nothing is copied).
    pub(crate) fn active_text_matches(&self, text: &str) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.active_text_matches(text))
    }

    /// Whether the text target in focus holds exactly `text` with its caret at `cursor`
    /// (nothing is copied).
    pub(crate) fn active_text_and_cursor_matches(&self, text: &str, cursor: usize) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.active_text_and_cursor_matches(text, cursor))
    }

    /// Returns the grid key-bar button at `(col, row)`, if any.
    pub(crate) fn key_bar_hit(&self, col: u16, row: u16) -> Option<BarKey> {
        self.app
            .try_borrow()
            .ok()
            .and_then(|app| app.key_bar_hit(col, row))
    }

    /// Whether grid cell `(col, row)` sits on the phone Send block beside the message box.
    pub(crate) fn is_composer_send_hit(&self, col: u16, row: u16) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.is_composer_send_hit(col, row))
    }

    /// Whether the full-screen picture viewer is open and topmost (not covered by Help or a
    /// modal popup), so touch pinch/pan gestures belong to the viewer rather than a popup.
    pub(crate) fn viewer_interactive(&self) -> bool {
        self.app
            .try_borrow()
            .map_or(self.viewer_open.get(), |app| app.viewer_interactive())
    }

    /// CSS pixel geometry and aspect-fitted `1.0x` picture size of the active viewer box,
    /// falling back to `#term`'s rectangle when no placement is drawn yet.
    pub(crate) fn viewer_box(&self) -> pointer::ViewerBox {
        let Some(term) = dom::element("term") else {
            return pointer::ViewerBox::from_rect(0.0, 0.0, 1.0, 1.0);
        };
        let tr = term.get_bounding_client_rect();
        let fallback = pointer::ViewerBox::from_rect(tr.left(), tr.top(), tr.width(), tr.height());
        let Some((cw, ch)) = self.cell_metrics.get() else {
            return fallback;
        };
        let Ok(app) = self.app.try_borrow() else {
            return fallback;
        };
        let Some(vp) = app
            .picture_placements()
            .iter()
            .find(|p| matches!(p.kind, PictureKind::Viewer))
        else {
            return fallback;
        };
        let vbox = pointer::ViewerBox::from_rect(
            tr.left() + f64::from(vp.x) * f64::from(cw),
            tr.top() + f64::from(vp.y) * f64::from(ch),
            f64::from(vp.width) * f64::from(cw),
            f64::from(vp.height) * f64::from(ch),
        );
        if let Some((src_w, src_h)) = app.picture_bitmap_size(vp.id) {
            vbox.with_image_size(src_w, src_h)
        } else {
            vbox
        }
    }

    pub(crate) fn viewer_blocks_single_touch(&self) -> bool {
        self.viewer_zoom
            .try_borrow()
            .is_ok_and(|vz| vz.blocks_single_touch())
    }

    pub(crate) fn viewer_reset_for_primary(&self, pointer: i32) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.reset_for_primary(pointer);
        }
    }

    pub(crate) fn viewer_sync_no_active_touches(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.sync_no_active_touches();
        }
    }

    pub(crate) fn viewer_clear_gesture(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.clear_gesture();
        }
    }

    pub(crate) fn viewer_pointer_down(&self, pointer: i32, x: f64, y: f64) -> pointer::PinchStart {
        let vbox = self.viewer_box();
        self.viewer_zoom
            .try_borrow_mut()
            .map_or(pointer::PinchStart::None, |mut vz| {
                vz.down(pointer, x, y, vbox)
            })
    }

    /// Feeds a touch `pointermove` into [`Self::viewer_zoom`], scheduling one coalesced rAF
    /// viewer repaint per vsync on transform change. Returns `(cancel_touch, blocks_single_touch)`.
    pub(crate) fn viewer_pointer_move(&self, pointer: i32, x: f64, y: f64) -> (bool, bool) {
        let vbox = self.viewer_box();
        let (mv, blocked) = match self.viewer_zoom.try_borrow_mut() {
            Ok(mut vz) => (vz.move_to(pointer, x, y, vbox), vz.blocks_single_touch()),
            Err(_) => return (false, false),
        };
        if mv.changed {
            self.ask_viewer_repaint();
        }
        (mv.started_pan || mv.started_swipe, blocked)
    }

    pub(crate) fn viewer_pointer_up(&self, pointer: i32, x: f64, y: f64) -> pointer::ViewerUp {
        self.viewer_zoom.try_borrow_mut().map_or_else(
            |_| pointer::ViewerUp::default(),
            |mut vz| vz.up(pointer, x, y),
        )
    }

    pub(crate) fn viewer_pointer_cancel(&self, pointer: i32) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.cancel(pointer);
        }
    }

    pub(crate) fn viewer_gesture_start(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.start_scale();
        }
    }

    pub(crate) fn viewer_gesture_change(&self, scale: f64, client_x: f64, client_y: f64) {
        let vbox = self.viewer_box();
        let changed = self
            .viewer_zoom
            .try_borrow_mut()
            .is_ok_and(|mut vz| vz.feed_scale(scale, client_x, client_y, vbox));
        if changed {
            self.ask_viewer_repaint();
        }
    }

    pub(crate) fn viewer_gesture_end(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.end_scale();
        }
    }

    fn sync_pictures_only(&self) -> bool {
        if self.stopped() {
            return true;
        }
        let Some(cell_size) = self.cell_metrics.get() else {
            return true;
        };
        let (Ok(mut app), Ok(mut bitmaps), Ok(mut pictures), Ok(vz)) = (
            self.app.try_borrow_mut(),
            self.bitmaps.try_borrow_mut(),
            self.pictures.try_borrow_mut(),
            self.viewer_zoom.try_borrow(),
        ) else {
            return false;
        };
        let theme_rev = app.theme_rev();
        let animate_allowed =
            !self.document_hidden.get() && self.window_focused.get() && app.pictures_may_move();
        pictures.sync(
            &mut app,
            &mut bitmaps,
            cell_size,
            dom::device_pixel_ratio(),
            theme_rev,
            vz.transform(),
            animate_allowed,
        );
        true
    }

    fn repaint_viewer_only(&self) {
        if !self.sync_pictures_only() {
            self.ask_viewer_repaint();
        }
    }

    /// Nudges the Matrix worker's sync after returning from background or regaining
    /// connectivity, rate-limited to at most once every 2 seconds.
    pub(crate) fn nudge_sync(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let mut gate = self.sync_nudge.get();
        if !gate.should_nudge(dom::now_ms()) {
            return;
        }
        self.sync_nudge.set(gate);
        self.run(Work::NudgeSync);
    }

    /// The browser has lost its network. The nudge that comes with the next one goes through
    /// however soon it is.
    pub(crate) fn network_gone(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        self.sync_nudge.set(page::SyncNudgeGate::default());
        self.run(Work::NetworkGone);
    }

    /// Pane bucket under `(column, row)` for resetting browser wheel fractional remainders
    /// when the pointer moves between panes or modals.
    pub(crate) fn scroll_pane_key(&self, column: u16, row: u16) -> u8 {
        self.app
            .try_borrow()
            .map_or(0, |app| app.scroll_pane_key(column, row))
    }

    /// Starts an inertia scroll glide from a touch swipe release velocity (`px/ms`).
    pub(crate) fn start_glide(
        self: &Rc<Self>,
        velocity_px_per_ms: f64,
        cell: (u16, u16),
        now_ms: f64,
    ) {
        if self.stopped() {
            return;
        }
        self.cancel_glide();
        let active = self.glide.try_borrow_mut().is_ok_and(|mut glide| {
            glide.start(velocity_px_per_ms, cell, now_ms);
            glide.is_active()
        });
        if active {
            self.schedule_frame();
        }
    }

    /// Cancels any active inertia glide immediately.
    pub(crate) fn cancel_glide(&self) {
        if let Ok(mut glide) = self.glide.try_borrow_mut() {
            glide.cancel();
        }
    }

    pub(crate) fn set_window_focused(&self, focused: bool) {
        if self.window_focused.replace(focused) != focused {
            if focused {
                self.grid_draw_needed.set(true);
                self.ask_frame();
            } else if !self.sync_pictures_only() {
                let mut bitmaps = self.bitmaps.try_borrow_mut().ok();
                if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
                    pictures.release_all_anims(bitmaps.as_deref_mut());
                }
                self.grid_draw_needed.set(true);
                self.ask_frame();
            }
        }
    }

    pub(crate) fn set_document_hidden(&self, hidden: bool) {
        if self.document_hidden.replace(hidden) != hidden {
            if hidden {
                if !self.sync_pictures_only() {
                    let mut bitmaps = self.bitmaps.try_borrow_mut().ok();
                    if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
                        pictures.release_all_anims(bitmaps.as_deref_mut());
                    }
                    self.grid_draw_needed.set(true);
                    self.ask_frame();
                }
            } else {
                self.grid_draw_needed.set(true);
                self.ask_frame();
            }
        }
    }

    pub(crate) fn pause_animations_for_pagehide(&self) {
        self.document_hidden.set(true);
        let mut bitmaps = self.bitmaps.try_borrow_mut().ok();
        if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
            pictures.release_all_anims(bitmaps.as_deref_mut());
        }
    }

    pub(crate) fn resume_after_pageshow(&self) {
        let hidden = dom::document_hidden();
        let focused = dom::has_document_focus();
        let hidden_changed = self.document_hidden.replace(hidden) != hidden;
        let focus_changed = self.window_focused.replace(focused) != focused;
        if hidden_changed || focus_changed {
            self.grid_draw_needed.set(true);
            self.ask_frame();
        }
    }

    /// Updates engine key-bar visibility and `#field` presentation when the primary
    /// pointer coarseness changes (e.g. tablet docking/undocking a mouse).
    pub(crate) fn update_coarse_pointer(self: &Rc<Self>, coarse: bool) {
        if self.stopped() {
            return;
        }
        let mut modality = self.pointer_modality.get();
        modality.on_coarse_media_change(coarse);
        self.pointer_modality.set(modality);
        let bar_visible = self.keybar_mode.visible(coarse);
        let bar_changed = self.app.try_borrow_mut().is_ok_and(|mut app| {
            let before = app.key_bar_visible();
            app.set_coarse_pointer(coarse);
            app.set_key_bar(bar_visible);
            app.set_browser_animation_limit(bitmaps::browser_anim_file_limit(coarse));
            before != bar_visible
        });
        let evicted = if let Ok(mut store) = self.bitmaps.try_borrow_mut() {
            let evicted = store.set_anim_limits(coarse);
            if !evicted.is_empty()
                && let Ok(mut pictures) = self.pictures.try_borrow_mut()
            {
                pictures.release_anim_ids(&evicted, &mut store);
            }
            evicted
        } else {
            Vec::new()
        };
        if !evicted.is_empty() {
            self.run(Work::BrowserAnimEvicted(evicted));
        }
        let was_overlay = self.field.is_overlay();
        let field_layout_changed = self
            .field
            .update_visibility(modality, self.keybar_mode == KeyBarMode::Never);
        self.sync_field(GestureFocus::None, true);
        self.sync_overlay_rect();
        if field_layout_changed {
            dom::dispatch_resize();
        } else if bar_changed || was_overlay != self.field.is_overlay() {
            self.ask_frame();
        }
    }

    /// The user tapped the page's own text field.
    pub(crate) fn field_tapped(&self) {
        if !self.stopped()
            && let Ok(mut app) = self.app.try_borrow_mut()
        {
            app.field_tapped();
        }
    }

    /// Updates hybrid-device pointer modality from `PointerEvent.pointerType` (`"touch"`
    /// vs `"mouse"`), immediately switching `#field` between `Overlay` and `Desktop` (or
    /// `Hidden` on a tablet, in `FieldMode::Auto`) without touching the grid key bar.
    pub(crate) fn observe_pointer_type(&self, pointer_type: &str) {
        if self.stopped() {
            return;
        }
        let mut modality = self.pointer_modality.get();
        if !modality.observe_pointer_type(pointer_type) {
            return;
        }
        self.pointer_modality.set(modality);
        let was_overlay = self.field.is_overlay();
        let field_layout_changed = self
            .field
            .update_visibility(modality, self.keybar_mode == KeyBarMode::Never);
        self.sync_field(GestureFocus::None, true);
        self.sync_overlay_rect();
        if field_layout_changed {
            dom::dispatch_resize();
        } else if was_overlay != self.field.is_overlay() {
            self.ask_frame();
        }
    }

    /// Re-positions `#field.mr-field-overlay` over the active text target's grid cells
    /// (relative to `body`, so it moves atomically with `--vv-top`/`--vv-left` and stays
    /// exact after viewport offset changes or resizes).
    pub(crate) fn sync_overlay_rect(&self) {
        if self.stopped() || !(self.field.is_overlay() || self.field.is_desktop()) {
            return;
        }
        let Some(cell_size) = self.cell_metrics.get() else {
            return;
        };
        let Ok(app) = self.app.try_borrow() else {
            return;
        };
        self.sync_overlay_rect_for(
            app.text_focus_rect(),
            cell_size,
            app.composer_first_row(),
            app.text_size(),
        );
    }

    fn sync_overlay_rect_for(
        &self,
        focus_rect: Option<CellRect>,
        cell_size: (f32, f32),
        composer_first_row: usize,
        text_size: u8,
    ) {
        // On a computer the place matters for an input method's window only. It is measured when
        // the grid or the box has moved, not with every frame: that would lay the page out once
        // more for each key.
        let desktop = self.field.is_desktop();
        let place = (focus_rect, cell_size, self.cached_grid.get());
        if !(self.field.is_overlay() || desktop)
            || (desktop && self.field_place.replace(Some(place)) == Some(place))
        {
            return;
        }
        let Some(term) = dom::element("term") else {
            return;
        };
        let Some(body) = dom::document().and_then(|d| d.body()) else {
            return;
        };
        let tr = term.get_bounding_client_rect();
        let br = body.get_bounding_client_rect();
        let origin_x = tr.left() - br.left();
        let origin_y = tr.top() - br.top();
        let cw = f64::from(cell_size.0);
        let ch = f64::from(cell_size.1);
        let rect = match focus_rect {
            Some((x, y, w, h)) if w > 0 && h > 0 => (
                origin_x + f64::from(x) * cw,
                origin_y + f64::from(y) * ch,
                f64::from(w) * cw,
                f64::from(h) * ch,
            ),
            _ => (
                origin_x,
                (tr.bottom() - br.top() - 1.0).max(origin_y),
                1.0,
                1.0,
            ),
        };
        self.field.sync_overlay_rect(rect);
        if !desktop && self.field.active_kind() == Some(TextKind::Composer) {
            let (_, _, inv_scale) = field::overlay_field_scale(text_size);
            let scroll_top =
                (composer_first_row as f64 * f64::from(cell_size.1) * inv_scale).round() as i32;
            self.field.sync_composer_scroll_top(scroll_top);
        }
    }

    fn set_latch(&self, latch: ModifierLatch) {
        let changed = self.app.try_borrow_mut().is_ok_and(|mut app| {
            let before = app.key_bar_latch();
            app.set_key_bar_latch(latch);
            before != latch
        });
        if changed {
            self.ask_frame();
        }
    }

    /// Feeds a `visualViewport` size sample into the hardware-keyboard tracker so a
    /// returning soft-keyboard shrink resets coarse-pointer Enter back to newline.
    pub(crate) fn observe_visual_viewport(&self, metrics: viewport::VisualViewportMetrics) {
        let mut hw = self.hardware_keyboard.get();
        hw.observe_viewport(metrics.width, metrics.height, metrics.scale);
        self.hardware_keyboard.set(hw);
    }

    pub(crate) fn on_composition_start(&self) {
        if !self.stopped() {
            self.field.on_composition_start();
        }
    }

    pub(crate) fn on_composition_end(&self, now_ms: f64) -> u64 {
        self.field.on_composition_end(now_ms)
    }

    pub(crate) fn take_composition_reread(&self, generation: u64) -> bool {
        self.field.take_composition_reread(generation)
    }

    pub(crate) fn cancel_composition_state(&self) {
        self.field.cancel_composition_state();
    }

    /// Routes a `keydown` inside `#field-text`, `#field-line`, or `#field-secret` using the active text
    /// kind, composition state, post-`compositionend` Enter guard, key-bar latch, effective
    /// pointer modality, and hardware-keyboard tracker. Returns `(action, had_bar_modifier)`.
    pub(crate) fn route_field_key(
        &self,
        down: &KeyDown<'_>,
        now_ms: f64,
    ) -> (FieldKeyAction, bool) {
        let mut latch = self.latch();
        let had_bar_modifier = latch.is_active();
        let kind = self
            .field
            .active_kind()
            .unwrap_or(TextKind::Line(LineKind::Identifier));
        let (completion_open, phone_enter_sends) =
            self.app.try_borrow().map_or((false, false), |app| {
                (app.completion_open(), app.phone_enter_sends())
            });
        let mut hw = self.hardware_keyboard.get();
        let action = field::route_field_key_guarded(
            down,
            &mut latch,
            kind,
            self.field.is_composing(),
            self.pointer_modality.get().effective_touch(),
            completion_open,
            &mut hw,
            phone_enter_sends,
            self.field.composition_guard(),
            now_ms,
        );
        self.field.guard_saw_key(down);
        self.hardware_keyboard.set(hw);
        self.set_latch(latch);
        (action, had_bar_modifier)
    }

    /// Handles a `beforeinput` event inside `#field-text`, `#field-line`, or `#field-secret`: joins
    /// step 14's Ctrl/Alt latch and turns soft-keyboard line breaks into `Submit` on
    /// single-line / secret fields (or `Enter` to accept an open completion popup).
    /// Returns `(action, had_bar_modifier)`.
    pub(crate) fn handle_field_beforeinput(
        &self,
        input_type: &str,
        data: Option<&str>,
    ) -> (BeforeInputAction, bool) {
        let mut latch = self.latch();
        let had_bar_modifier = latch.is_active();
        let kind = self
            .field
            .active_kind()
            .unwrap_or(TextKind::Line(LineKind::Identifier));
        let (completion_open, phone_enter_sends) =
            self.app.try_borrow().map_or((false, false), |app| {
                (app.completion_open(), app.phone_enter_sends())
            });
        let phone = field::PhoneKeyboard {
            coarse_pointer: self.pointer_modality.get().effective_touch(),
            hardware_active: self.hardware_keyboard.get().is_active(),
            enter_sends: phone_enter_sends,
        };
        let action = field::beforeinput_action_for(
            input_type,
            data,
            &mut latch,
            kind,
            self.field.is_composing(),
            completion_open,
            phone,
        );
        self.set_latch(latch);
        (action, had_bar_modifier)
    }

    /// Mirrors the active theme's palette colours to `:root` if `App::theme_rev()` moved.
    fn sync_theme(&self) {
        let update = self.app.try_borrow().ok().and_then(|app| {
            let rev = app.theme_rev();
            (self.theme_rev.get() != Some(rev)).then(|| {
                self.theme_rev.set(Some(rev));
                app.page_colors()
            })
        });
        if let Some(colors) = update {
            self.apply_theme_colors(colors);
        }
    }

    fn apply_theme_colors(&self, colors: PageColors) {
        dom::apply_page_colors(colors);
        self.apply_default_cell_colors(colors);
        self.keep_page_colors();
    }

    /// Keeps the colours the page starts with next time, for the system in dark and in light
    /// mode: `early.js` gives them to the page before the first paint. The demo writes
    /// nothing.
    fn keep_page_colors(&self) {
        if self.demo {
            return;
        }
        let schemes = [ColorScheme::Dark, ColorScheme::Light];
        let Ok(kept) = self
            .app
            .try_borrow()
            .map(|app| schemes.map(|scheme| app.page_colors_in(scheme).map(page::kept_colors)))
        else {
            return;
        };
        for (scheme, colors) in schemes.into_iter().zip(kept) {
            let key = page::kept_colors_key(scheme);
            // Refused by a full or forbidden storage: that start has the system's colours.
            let _ = match colors {
                Some(colors) => dom::local_set(key, &colors),
                None => dom::local_remove(key),
            };
        }
    }

    fn apply_default_cell_colors(&self, colors: PageColors) {
        let next = default_cell_colors(colors, self.color_scheme.get());
        if self.default_colors.get() != next {
            self.default_colors.set(next);
            if let Ok(mut terminal) = self.terminal.try_borrow_mut() {
                terminal.backend_mut().set_default_colors(next.0, next.1);
            }
        }
    }

    /// Mirrors `App::text_focus()` into `#field` without holding the `App` borrow while
    /// touching the DOM (since `.focus()` may fire synchronous DOM listeners). What the field
    /// holds is written anew, also in the middle of a composition, with `force_sync` and when
    /// it was typed for another place or went nowhere (`App::take_field_stale`, asked here for
    /// every caller).
    fn sync_field(&self, gesture: GestureFocus, force_sync: bool) {
        if !self.field.active() && !self.field.has_secret_dirty() {
            return;
        }
        let (focus, stale, phone_enter_sends) =
            self.app
                .try_borrow_mut()
                .map_or((None, false, false), |mut app| {
                    let stale = app.take_field_stale();
                    (app.text_focus(), stale, app.phone_enter_sends())
                });
        let force_sync = force_sync || stale;
        if self.field.is_desktop() {
            let (covered, mac) = (self.video_interactive(), self.field.is_mac());
            let dead_key = self.field.typing().after_dead() || self.field.is_composing();
            let wanted = Wanted::new(focus.as_ref(), covered, mac, dead_key).takes_focus();
            self.field.sync_desktop(focus.as_ref(), wanted, force_sync);
            return;
        }
        self.field
            .sync(focus.as_ref(), gesture, force_sync, phone_enter_sends);
    }

    /// Gives the field on a computer the focus back when nothing on the page has it.
    pub(crate) fn recover_field_focus(&self) {
        if !self.stopped() && self.field.lost_focus() {
            self.sync_field(GestureFocus::None, false);
        }
    }

    /// What happens to a `keydown` on a computer ([`Typing::keydown`]); `in_field`: the field
    /// has it. The page has it where the field has not the focus. A plain dead key brings the
    /// focus there if text is typed here at all: some systems then still make the accent, and
    /// the others the letter.
    pub(crate) fn desktop_keydown(&self, down: &KeyDown<'_>, in_field: bool) -> Step {
        let mut in_field = in_field;
        let confirms = self.field.composition_guard().ignores(down, dom::now_ms());
        self.field.guard_saw_key(down);
        if confirms {
            return Step::Stop;
        }
        if !in_field && typing::is_plain_dead(down) {
            let covered = self.video_interactive();
            let focus = self.app.try_borrow().ok().and_then(|app| app.text_focus());
            if Wanted::new(focus.as_ref(), covered, self.field.is_mac(), true).takes_focus() {
                self.field.sync_desktop(focus.as_ref(), true, false);
                in_field = self.field.is_dom_focused();
            }
        }
        let (mut typing, mut latch) = (self.field.typing(), self.latch());
        let step = self.app.try_borrow().map_or(Step::Native, |app| {
            typing.keydown(down, in_field, self.field.is_mac(), &mut latch, &*app)
        });
        self.field.set_typing(typing);
        self.set_latch(latch);
        step
    }

    /// What the field on a computer holds now, as an edit of the app's text: the field may have
    /// only a part of that. `None` where it is no part of what the app has by now; the field is
    /// then written anew.
    pub(crate) fn desktop_edit(&self) -> Option<InputEvent> {
        let (value, caret) = self.field.read_value_and_cursor()?;
        let part = self.field.part();
        let (text, cursor) = if part.is_whole() {
            (value, caret)
        } else {
            let focus = self.app.try_borrow().ok()?.text_focus()?;
            part.put_back(focus.text(), &value, caret)?
        };
        Some(InputEvent::Edit { text, cursor })
    }

    /// The field takes on what the app has now; a composition in it goes on.
    pub(crate) fn follow_app(&self) {
        self.sync_field(GestureFocus::None, false);
    }

    /// Writes the field on a computer anew from the app.
    pub(crate) fn rewrite_field(&self) {
        self.sync_field(GestureFocus::None, true);
    }

    /// Whether the app handles `key` in its current screen (docs/WEB-PHASE-2.md §2).
    pub(crate) fn binds(&self, key: KeyEvent) -> bool {
        self.app.try_borrow().is_ok_and(|app| app.binds(key))
    }

    /// Current `Ctrl`/`Alt` latch state of the grid key bar.
    pub(crate) fn latch(&self) -> ModifierLatch {
        self.app
            .try_borrow()
            .map(|app| app.key_bar_latch())
            .unwrap_or_default()
    }

    /// Whether either key-bar modifier is currently latched or locked.
    pub(crate) fn latch_active(&self) -> bool {
        self.latch().is_active()
    }

    /// Translates `down` with any active key-bar modifiers and consumes one-shot latches
    /// when a real key is produced.
    pub(crate) fn apply_keydown(&self, down: KeyDown<'_>) -> Option<KeyEvent> {
        let mut latch = self.latch();
        let key = keybar::apply_keydown(&mut latch, down);
        self.set_latch(latch);
        key
    }

    /// Translates `down` using the current key-bar latch without consuming one-shot
    /// latches (used to query [`Self::binds`] while routing keys on `#video-overlay`).
    pub(crate) fn peek_keydown(&self, down: KeyDown<'_>) -> Option<KeyEvent> {
        let mut latch = self.latch();
        keybar::apply_keydown(&mut latch, down)
    }

    /// Clears one-shot latches (`Latched -> Off`) while keeping locked modifiers.
    pub(crate) fn clear_latched(&self) -> bool {
        let mut latch = self.latch();
        let changed = latch.clear_latched();
        if changed {
            self.set_latch(latch);
        }
        changed
    }

    /// Handles a tap on one of the engine-drawn key bar's cells in `#term`.
    pub(crate) fn press_bar_key(self: &Rc<Self>, key: BarKey) {
        if self.stopped() {
            return;
        }
        let (event, dirty) = self.app.try_borrow_mut().map_or((None, false), |mut app| {
            (app.press_bar_key(key), app.take_dirty())
        });
        if dirty {
            self.ask_frame();
        }
        if let Some(event) = event {
            let gesture = if key == BarKey::Paste {
                GestureFocus::Preserve
            } else {
                GestureFocus::KeyOrBar
            };
            self.run_in_field(event, gesture);
        }
    }

    /// Hands the app an event of the key bar or a key pressed in the text field, after what it
    /// does first with the text selected there. A range given up is so in the field too: its
    /// sync never writes over one, and the next letter typed would replace it all.
    pub(crate) fn run_in_field(self: &Rc<Self>, event: InputEvent, gesture: GestureFocus) {
        if let Some(mut selected) = self.field.selected() {
            let (start, end) = (selected.start, selected.end);
            if selected.kind == TextKind::Composer {
                self.set_composer_selection(Some((start, end)));
            }
            let completion_open = self.app.try_borrow().is_ok_and(|app| app.completion_open());
            match field::selected_step(&event, selected.kind, completion_open) {
                SelectedStep::Keep => {}
                SelectedStep::Caret { to_end, done } => {
                    let cursor = if to_end { end } else { start };
                    self.field.put_caret(&selected.text, cursor);
                    self.set_composer_selection(None);
                    let text = std::mem::take(&mut *selected.text);
                    self.run_gesture(Work::Input(InputEvent::Edit { text, cursor }), gesture);
                    if done {
                        return;
                    }
                }
                SelectedStep::Delete => {
                    let edit = field::without_selected(&selected.text, start, end);
                    self.run_gesture(Work::Input(edit), gesture);
                    return;
                }
            }
        }
        self.run_gesture(Work::Input(event), gesture);
    }

    /// Handles a long-press (>= 450 ms) on `Ctrl` or `Alt` on the key bar: locks the
    /// modifier across keys and shows the one-time release hint toast.
    pub(crate) fn long_press_bar_key(&self, key: BarKey) {
        if self.stopped() {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.long_press_bar_key(key);
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    /// Mirrors a non-collapsed DOM selection (or clears it) into `App`'s composer.
    pub(crate) fn set_composer_selection(&self, range: Option<(usize, usize)>) {
        if self.stopped() {
            return;
        }
        if self.busy.get() {
            self.queue
                .borrow_mut()
                .push_back((Work::ComposerSelection(range), GestureFocus::None));
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.set_composer_selection(range);
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    /// Clears active room-filter focus after the shell's native text control loses DOM
    /// focus, skipping queued work when the room filter is not currently active.
    pub(crate) fn clear_room_filter_active(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        if self
            .app
            .try_borrow()
            .is_ok_and(|app| !app.room_filter_active())
        {
            return;
        }
        self.run(Work::ClearRoomFilterActive);
    }

    /// Handles a tap on the phone Send block beside the message box: submits the composer
    /// when enabled while preserving soft-keyboard focus state (no blur if open, no
    /// unsolicited open if the timeline was focused).
    pub(crate) fn press_composer_send(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        if !self
            .app
            .try_borrow()
            .is_ok_and(|app| app.composer_send_available())
        {
            return;
        }
        self.clear_latched();
        self.run_gesture(
            Work::Input(InputEvent::Shell(
                matrix_rat_engine::engine::ShellCommand::SendComposer,
            )),
            GestureFocus::Preserve,
        );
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

    /// A session is kept from here on: the browser is asked to keep it, and the loader
    /// knows whose it is.
    fn on_logged_in(&self) {
        dom::note_own_login(true);
        if !self.storage_kept.replace(true) {
            wasm_bindgen_futures::spawn_local(dom::keep_storage());
        }
    }

    /// Tears down session-owned DOM and media resources when a session ends at `event`.
    fn on_session_ended(self: &Rc<Self>, event: &MatrixEvent) {
        if matches!(event, MatrixEvent::LoggedOut) {
            // Also where no room was open since the page was loaded.
            dom::session_remove(OPEN_ROOM_KEY);
            dom::session_remove(LOAD_AGAIN_KEY);
        }
        // What was being written, unless the worker stopped the page.
        crate::written::on_session_end(event);
        // Sound, video, and any active recording belonged to the session.
        self.stop_audio(false);
        self.close_video(false);
        self.clear_emoji();
        self.cancel_recording();
        self.cancel_composition_state();
        self.clear_badge();
        files_dom::let_go_of_downloads();
        self.files.clear_pending();
        crate::encode_dom::terminate();
        notify_dom::clear_notice_key_cache();
        if page::nobody_logged_in(event) {
            dom::note_own_login(false);
            notify_dom::close_all_notifications(self);
        }
        if let Ok(mut avatars) = self.avatars.try_borrow_mut() {
            avatars.clear();
        }
        if let Ok(mut backdrop) = self.backdrop.try_borrow_mut() {
            backdrop.clear();
        }
        if let Ok(mut jumbo) = self.jumbo.try_borrow_mut() {
            jumbo.clear();
        }
        if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
            pictures.clear();
        }
        if self.viewer_open.replace(false) {
            dom::set_viewer_open(false);
        }
        self.last_viewer_id.set(None);
        self.last_viewer_gen.set(None);
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.reset();
        }
        if let Ok(mut queue) = self.decode_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut queue) = self.avatar_downscale_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut bitmaps) = self.bitmaps.try_borrow_mut() {
            bitmaps.clear();
        }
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
            if let Some(event) = held.pop() {
                self.queue
                    .borrow_mut()
                    .push_back((Work::Matrix(event), GestureFocus::None));
            }
            return !self.stopped();
        }
        if let Some(event) = held.peek().filter(|event| page::is_session_ended(event)) {
            self.on_session_ended(event);
        }
        let mut logged_in = false;
        let mut reconnected = false;
        let mut room_changed = false;
        let mut worker_stop_reason: Option<&'static str> = None;
        let effects = {
            let mut app = self.app.borrow_mut();
            let _ = page::apply_matrix_batch(
                held,
                dom::now_ms,
                page::MATRIX_BATCH_BUDGET_MS,
                |event| {
                    // Defensive on wasm32 (`panic = abort` normally stops via the page hook
                    // before any supervisor runs), kept in sync with native `WorkerCrashed`
                    // and `WorkerNeedsRestart` (A4-4 IndexedDB drop fence timeout, `L4`).
                    if matches!(event, MatrixEvent::WorkerCrashed) {
                        worker_stop_reason = Some("matrix-rat stopped unexpectedly.");
                        return true;
                    }
                    if matches!(event, MatrixEvent::WorkerNeedsRestart) {
                        worker_stop_reason = Some(
                            "Previous connection did not finish shutting down; please reload.",
                        );
                        return true;
                    }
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
                },
            );
            self.take_effects(&mut app)
        };
        if let Some(reason) = worker_stop_reason {
            self.busy.set(false);
            self.stop(reason);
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
        let logged_in = matches!(work, Work::Matrix(MatrixEvent::LoggedIn { .. }));
        if let Work::Matrix(event) = &work
            && page::is_session_ended(event)
        {
            self.on_session_ended(event);
        }
        if matches!(&work, Work::Input(event) if field::cancels_composition(event)) {
            self.cancel_composition_state();
        }
        let force_sync = !matches!(
            work,
            Work::Input(InputEvent::Edit { .. } | InputEvent::Scroll { .. })
                | Work::ComposerSelection(_)
                | Work::ClearRoomFilterActive
                | Work::Tick
                | Work::Deadlines
                | Work::Matrix(_)
                | Work::Scheme(_)
                | Work::ReducedMotion(_)
                | Work::StorageEstimate { .. }
                | Work::PushSubscribed { .. }
                | Work::PushUnsubscribed { .. }
                | Work::PushChanged
                | Work::PushShown
                | Work::UpdateBanner(_)
                | Work::StepTextSize(_)
                | Work::BrowserImageDecoded { .. }
                | Work::BrowserImageRgba { .. }
                | Work::BrowserAvatarScaled { .. }
                | Work::AvatarImageLoaded(_)
                | Work::AvatarImageFailed(_)
                | Work::BrowserAnimStored(_)
                | Work::BrowserAnimEvicted(_)
                | Work::BrowserAnimNoRoom(_)
                | Work::AnimLoadFailed(_)
                | Work::FlushDraft
                | Work::NudgeSync
                | Work::NetworkGone
                | Work::PauseSync
                | Work::ResumeSync
                | Work::SyntaxesLoaded
                | Work::Audio(_)
                | Work::Video(_)
                | Work::VideoDownload
                | Work::CloseVideo
                | Work::EmojiQuery(_)
                | Work::EmojiCategory(_)
                | Work::EmojiScrollCategory(_)
                | Work::EmojiSelect(_)
                | Work::EmojiVisibleEmotes(_)
                | Work::EmojiTogglePack(_)
                | Work::Recording(_)
                | Work::StopRecording
                | Work::CancelRecording
        );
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
        if let Work::AnimLoadFailed(anim_id) = work
            && let Ok(mut store) = self.bitmaps.try_borrow_mut()
        {
            store.remove_anim_blob(anim_id);
            if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
                pictures.release_anim_ids(&[anim_id], &mut store);
            }
        }
        // A paste takes the place of what is selected. Read before the app is borrowed.
        let selected = matches!(work, Work::ClipboardPaste { .. })
            .then(|| self.field.selected())
            .flatten();
        let (effects, room_changed) = {
            let mut app = self.app.borrow_mut();
            match work {
                Work::Input(event) => {
                    // The permission may have been changed in the browser's own
                    // settings while another window had the focus.
                    let gained = matches!(event, InputEvent::FocusGained);
                    app.on_event(event);
                    if gained {
                        app.on_notification_permission(dom::notification_permission());
                    }
                }
                Work::ComposerSelection(range) => app.set_composer_selection(range),
                Work::ClearRoomFilterActive => {
                    let _ = app.clear_room_filter_active();
                }
                Work::Tick => app.on_tick(),
                // Each does its search only if its deadline has come.
                Work::Deadlines => {
                    app.tick_global_search();
                    app.tick_user_search();
                    app.tick_dir_search();
                }
                Work::Scheme(scheme) => {
                    self.color_scheme.set(scheme);
                    self.scheme_changed.set(true);
                    app.on_color_scheme(scheme);
                }
                Work::ReducedMotion(reduced) => {
                    app.set_reduced_motion(reduced);
                }
                Work::Matrix(event) => app.on_matrix(event),
                Work::Files(place, files) => app.on_files_for(&place, files),
                Work::ReadingFiles(count) => app.set_reading_files(count),
                Work::OpenRefused => app.on_open_refused(),
                Work::CrashNoteCleared(cleared) => app.finish_clear_crash_note(cleared),
                Work::CopyFailed => app.on_copy_failed(),
                Work::ClipboardPaste { id, text } => {
                    if let Some(old) = selected
                        && app.takes_clipboard_paste(id, &text)
                    {
                        app.on_event(field::without_selected(&old.text, old.start, old.end));
                    }
                    app.on_clipboard_paste(id, text);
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
                } => app.emoji_pick_at(index, rev, keep_open),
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
            (self.take_effects(&mut app), room_changed)
        };
        if room_changed {
            self.cancel_composition_state();
        }
        self.carry_out(effects);
        if logged_in {
            self.on_logged_in();
        }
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
            let deadline = [
                app.search_debounce_deadline(),
                app.user_search_debounce_deadline(),
                app.dir_search_debounce_deadline(),
            ]
            .into_iter()
            .flatten()
            .min();
            let rev = app.theme_rev();
            let theme_update = (self.theme_rev.get() != Some(rev)).then(|| {
                self.theme_rev.set(Some(rev));
                app.page_colors()
            });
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

    fn sync_overlay_history(self: &Rc<Self>) {
        if self.stopped() || self.overlay_history.get().is_disabled() {
            return;
        }
        let Ok(app) = self.app.try_borrow() else {
            return;
        };
        let overlay_open = app.has_dismissible_overlay();
        drop(app);
        if self.use_close_watcher {
            self.sync_close_watcher(overlay_open);
            return;
        }
        let mut history = self.overlay_history.get();
        let action = history.sync(overlay_open);
        self.overlay_history.set(history);
        self.apply_overlay_history_action(action);
    }

    fn sync_close_watcher(self: &Rc<Self>, overlay_open: bool) {
        if overlay_open {
            if self.close_watcher_failed.get() {
                return;
            }
            let Ok(slot) = self.close_watcher.try_borrow() else {
                return;
            };
            if slot.is_some() {
                return;
            }
            drop(slot);
            let id = self.close_watcher_seq.get().wrapping_add(1);
            self.close_watcher_seq.set(id);
            let weak = Rc::downgrade(self);
            match dom::ActiveCloseWatcher::create(move || {
                if let Some(shell) = weak.upgrade() {
                    shell.on_close_watcher_close(id);
                }
            }) {
                Some(watcher) => {
                    if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
                        *slot = Some(watcher);
                    }
                }
                None => {
                    self.close_watcher_failed.set(true);
                    dom::log_kind("a close watcher could not be made");
                }
            }
        } else {
            self.close_watcher_failed.set(false);
            if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
                slot.take();
            }
        }
    }

    fn on_close_watcher_close(self: &Rc<Self>, id: u64) {
        if self.stopped()
            || self.overlay_history.get().is_disabled()
            || self.close_watcher_seq.get() != id
        {
            return;
        }
        // Drop the consumed watcher before dispatching Esc so sync_overlay_history()
        // inside run() creates a fresh CloseWatcher if another overlay remains open.
        if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
            slot.take();
        }
        self.run(Work::Input(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ))));
    }

    fn apply_overlay_history_action(&self, action: page::HistoryAction) {
        match action {
            page::HistoryAction::None | page::HistoryAction::DismissOverlay => {}
            page::HistoryAction::PushSentinel => {
                if !dom::push_overlay_history_sentinel() {
                    let mut history = self.overlay_history.get();
                    history.on_push_failed();
                    self.overlay_history.set(history);
                }
            }
            page::HistoryAction::PopSentinel => {
                if !dom::pop_overlay_history_sentinel() {
                    let mut history = self.overlay_history.get();
                    history.on_back_failed();
                    self.overlay_history.set(history);
                }
            }
        }
    }

    fn disable_overlay_history(&self) {
        let mut history = self.overlay_history.get();
        history.disable();
        self.overlay_history.set(history);
        self.close_watcher_failed.set(false);
        if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
            slot.take();
        }
    }

    /// Handles browser `popstate` (Android Back fallback on browsers without
    /// `CloseWatcher`): dismisses the topmost overlay via `Esc` when our single sentinel
    /// is popped, or ignores synthetic `popstate` events from our own sentinel cleanup.
    pub(crate) fn on_popstate(self: &Rc<Self>, is_sentinel_state: bool) {
        if self.stopped() || self.use_close_watcher {
            return;
        }
        let mut history = self.overlay_history.get();
        let action = history.on_popstate(is_sentinel_state);
        self.overlay_history.set(history);
        match action {
            page::HistoryAction::DismissOverlay => {
                self.run(Work::Input(InputEvent::Key(KeyEvent::new(
                    KeyCode::Esc,
                    KeyModifiers::NONE,
                ))));
            }
            page::HistoryAction::None
            | page::HistoryAction::PushSentinel
            | page::HistoryAction::PopSentinel => self.apply_overlay_history_action(action),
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

    /// Someone else set the badge: the next effects write the page's own again.
    fn forget_badge(&self) {
        let mut badge = self.badge.get();
        badge.forget();
        self.badge.set(badge);
    }

    fn clear_badge(&self) {
        let mut badge = self.badge.get();
        if badge.clear() {
            self.badge.set(badge);
            dom::clear_app_badge();
        }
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
                // Composer menu "Paste" fallback on mobile: read plain text inside the
                // user's tap gesture via `navigator.clipboard.readText()`.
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
                        Ok(blob) => {
                            let outcome = if let Ok(mut store) = self.bitmaps.try_borrow_mut() {
                                let outcome = store.insert_anim_blob(anim_id, blob, byte_len);
                                if !outcome.evicted.is_empty()
                                    && let Ok(mut pictures) = self.pictures.try_borrow_mut()
                                {
                                    pictures.release_anim_ids(&outcome.evicted, &mut store);
                                }
                                outcome
                            } else {
                                bitmaps::AnimInsertOutcome::default()
                            };
                            if !outcome.evicted.is_empty() {
                                self.run(Work::BrowserAnimEvicted(outcome.evicted));
                            }
                            if outcome.stored {
                                self.run(Work::BrowserAnimStored(anim_id));
                            } else {
                                self.run(Work::BrowserAnimNoRoom(anim_id));
                            }
                        }
                        Err(_) => {
                            self.run(Work::BrowserAnimNoRoom(anim_id));
                        }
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

    /// Arms the browser session write fence synchronously (`H1` / `M1`) so `token_saver`,
    /// `SaveDraft`, `UnknownToken`, and session storage helpers cannot write while this
    /// page has given up `mr.worker`.
    pub(crate) fn arm_write_fence(&self) {
        set_browser_write_fenced(true);
        if let Some(worker) = &self.worker {
            worker.arm_write_fence();
        }
    }

    /// Disarms the browser session write fence once `mr.worker` has been cleanly re-acquired
    /// on `resume`.
    pub(crate) fn disarm_write_fence(&self) {
        set_browser_write_fenced(false);
        if let Some(worker) = &self.worker {
            worker.disarm_write_fence();
        }
    }

    /// Another page of matrix-rat took over while this page still held `mr.worker`
    /// (`lock`): flushes draft & tokens cleanly, stops worker, and shows `text`.
    pub(crate) fn lose(&self, text: &str) {
        self.end_well(text, false);
    }

    /// What the page says where it must not load again by itself: a new start would not have
    /// all that is written and not sent, or leaving the page by hand would make the browser
    /// ask ([`Self::reload_held`]). Nor while the app is busy, when nobody can tell.
    pub(crate) fn reload_by_hand(&self) -> Option<String> {
        let loses = self.reload_loses();
        if loses == Some(ReloadLoses::default()) && self.drafts_stored() {
            return None;
        }
        Some(page::reload_to_continue(loses.unwrap_or_default()))
    }

    /// What the page says when another tab took over: `said`, and what its Reload loses. (Asked
    /// before the page stops, which lets go of the files.)
    pub(crate) fn taken_over(&self, said: &str) -> String {
        page::with_what_is_lost(said, self.reload_loses().unwrap_or_default())
    }

    /// Whether the store holds all that is written and not sent, as far as known.
    fn drafts_stored(&self) -> bool {
        !self.draft_refused.get() && self.app.try_borrow().is_ok_and(|app| app.drafts_stored())
    }

    /// Session ownership was already lost (e.g. taken over while frozen, `H1`): arms the
    /// write fence, abandons the worker WITHOUT saving drafts, uploads, or tokens, and
    /// shows `text` with Reload.
    pub(crate) fn abandon(&self, text: &str) {
        self.end_well(text, true);
    }

    /// Invoked by the pure-JS trap guard before releasing Web Locks (`M1`): arms the
    /// write fence and abandons the worker WITHOUT touching the crash overlay (which JS
    /// owns for the trap note).
    pub(crate) fn abandon_for_trap(&self) {
        self.stop_inner("", true, false);
    }

    pub(crate) fn on_update_prompt(&self, banner: UpdateBanner) {
        if self.stopped() {
            return;
        }
        if self.busy.get() {
            self.queue
                .borrow_mut()
                .push_back((Work::UpdateBanner(banner), GestureFocus::None));
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.set_update_banner(banner);
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    pub(crate) fn set_page_note_if_none(&self, note: &'static str) {
        if self.stopped() {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut()
            && !app.has_page_note()
        {
            app.set_page_note(Some(note));
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    fn pump_decode_queue(self: &Rc<Self>) {
        loop {
            if self.stopped() {
                return;
            }
            let next = self
                .decode_queue
                .try_borrow_mut()
                .ok()
                .and_then(|mut q| q.pop_ready());
            let Some((generation, job)) = next else {
                return;
            };
            let weak = Rc::downgrade(self);
            wasm_bindgen_futures::spawn_local(async move {
                matrix_rat_engine::engine::yield_turn().await;
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let id = job.id;
                let stale = shell.stopped()
                    || shell
                        .decode_queue
                        .try_borrow()
                        .is_ok_and(|q| q.generation() != generation);
                if stale {
                    if let Ok(mut q) = shell.decode_queue.try_borrow_mut() {
                        let _ = q.finish_one(id);
                    }
                    shell.pump_decode_queue();
                    return;
                }
                let anim_id = job.anim_id;
                let decoded = bitmaps::decode_bitmap_keeping_blob(
                    job.bytes,
                    job.mime,
                    job.original,
                    job.target,
                    anim_id.is_some(),
                )
                .await;
                if let Some(supported) = bitmaps::resize_supported()
                    && let Ok(mut q) = shell.decode_queue.try_borrow_mut()
                {
                    q.set_resize_supported(supported);
                }
                let cancelled = shell
                    .decode_queue
                    .try_borrow_mut()
                    .is_ok_and(|mut q| q.finish_one(id));
                let mut anim_outcome: Option<(u64, bitmaps::AnimInsertOutcome)> = None;
                let result = if let Some(shell) = weak.upgrade() {
                    let stale = cancelled
                        || shell.stopped()
                        || shell
                            .decode_queue
                            .try_borrow()
                            .is_ok_and(|q| q.generation() != generation);
                    match decoded {
                        Ok((bitmap, kept)) if stale => {
                            drop(kept);
                            bitmap.close();
                            None
                        }
                        Ok((bitmap, kept)) => {
                            let size = (bitmap.width(), bitmap.height());
                            if let Ok(mut store) = shell.bitmaps.try_borrow_mut() {
                                store.insert(id, bitmap);
                                if let (Some(aid), Some((blob, byte_len))) = (anim_id, kept) {
                                    let outcome = store.insert_anim_blob(aid, blob, byte_len);
                                    if !outcome.evicted.is_empty()
                                        && let Ok(mut pictures) = shell.pictures.try_borrow_mut()
                                    {
                                        pictures.release_anim_ids(&outcome.evicted, &mut store);
                                    }
                                    anim_outcome = Some((aid, outcome));
                                }
                            } else {
                                drop(kept);
                                bitmap.close();
                            }
                            Some(Ok(size))
                        }
                        Err(_) if stale => None,
                        Err(reason) => Some(Err(reason)),
                    }
                } else {
                    if let Ok((bitmap, kept)) = decoded {
                        drop(kept);
                        bitmap.close();
                    }
                    None
                };
                if let Some(shell) = weak.upgrade() {
                    if let Some((aid, outcome)) = anim_outcome {
                        if !outcome.evicted.is_empty() {
                            shell.run(Work::BrowserAnimEvicted(outcome.evicted));
                        }
                        if outcome.stored {
                            shell.run(Work::BrowserAnimStored(aid));
                        } else {
                            shell.run(Work::BrowserAnimNoRoom(aid));
                        }
                    }
                    if let Some(result) = result {
                        shell.run(Work::BrowserImageDecoded { id, result });
                    }
                    shell.pump_decode_queue();
                }
            });
        }
    }

    /// Drains [`Self::avatar_downscale_queue`] strictly one avatar at a time (`H1`),
    /// skipping evicted/superseded jobs (`images N1`), bounding each job with
    /// [`bitmaps::AVATAR_DOWNSCALE_TIMEOUT`] so one hung decode never stalls the queue
    /// (`images N2`), and dropping stale results after logout or stop.
    fn pump_avatar_downscale_queue(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let next = self
            .avatar_downscale_queue
            .try_borrow_mut()
            .ok()
            .and_then(|mut q| {
                q.pop_ready_matching(|job_id| {
                    self.app
                        .try_borrow()
                        .is_ok_and(|app| app.has_pending_avatar_rescale(job_id))
                })
            });
        let Some((generation, job)) = next else {
            return;
        };
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            matrix_rat_engine::engine::yield_turn().await;
            let Some(shell) = weak.upgrade() else {
                return;
            };
            let id = job.id;
            let stale = shell.stopped()
                || shell
                    .avatar_downscale_queue
                    .try_borrow()
                    .is_ok_and(|q| q.generation() != generation)
                || !shell
                    .app
                    .try_borrow()
                    .is_ok_and(|app| app.has_pending_avatar_rescale(id));
            if stale {
                if let Ok(mut q) = shell.avatar_downscale_queue.try_borrow_mut() {
                    q.finish_one(id);
                }
                shell.pump_avatar_downscale_queue();
                return;
            }
            let result = bitmaps::run_avatar_downscale_with_deadline(
                bitmaps::downscale_avatar_blob(job.payload, job.original, job.crop),
                matrix_rat_engine::engine::sleep_until(
                    matrix_rat_engine::engine::Instant::now() + bitmaps::AVATAR_DOWNSCALE_TIMEOUT,
                ),
            )
            .await;
            let Some(shell) = weak.upgrade() else {
                return;
            };
            if let Ok(mut q) = shell.avatar_downscale_queue.try_borrow_mut() {
                q.finish_one(id);
            }
            let stale = shell.stopped()
                || shell
                    .avatar_downscale_queue
                    .try_borrow()
                    .is_ok_and(|q| q.generation() != generation);
            if !stale {
                shell.run(Work::BrowserAvatarScaled { id, result });
            }
            shell.pump_avatar_downscale_queue();
        });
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
        self.clear_badge();
        files_dom::let_go_of_downloads();
        self.files.clear_pending();
        crate::encode_dom::terminate();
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
        notify_dom::clear_notice_key_cache();
        if let Ok(mut avatars) = self.avatars.try_borrow_mut() {
            avatars.clear();
        }
        if let Ok(mut backdrop) = self.backdrop.try_borrow_mut() {
            backdrop.clear();
        }
        if let Ok(mut jumbo) = self.jumbo.try_borrow_mut() {
            jumbo.clear();
        }
        if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
            pictures.clear();
        }
        if self.viewer_open.replace(false) {
            dom::set_viewer_open(false);
        }
        self.last_viewer_id.set(None);
        self.last_viewer_gen.set(None);
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.reset();
        }
        if let Ok(mut queue) = self.decode_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut queue) = self.avatar_downscale_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut bitmaps) = self.bitmaps.try_borrow_mut() {
            bitmaps.clear();
        }
        // Sound, video, and any active recording stop with the app; mic tracks, Blobs,
        // and the off-DOM `AudioOut` (which unregisters itself from crash teardown on
        // drop) are released cleanly.
        self.voice.cancel();
        if let Ok(mut slot) = self.audio.try_borrow_mut()
            && let Some(out) = slot.take()
        {
            let _ = out.close(false);
            drop(out);
        }
        self.close_video(true);
        self.clear_emoji();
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

    /// The grid as it is on the page now, for the pointer's cell.
    pub(crate) fn grid(&self, term: &Element) -> Option<pointer::Grid> {
        let terminal = self.terminal.try_borrow().ok()?;
        let size = terminal.size().ok()?;
        let (cell_width, cell_height) = terminal.backend().cell_size_css_px();
        let rect = term.get_bounding_client_rect();
        let grid = pointer::Grid {
            left: rect.left(),
            top: rect.top(),
            cell_width: f64::from(cell_width),
            cell_height: f64::from(cell_height),
            columns: size.width,
            rows: size.height,
        };
        self.cached_grid.set(Some(grid));
        Some(grid)
    }

    /// Cached grid geometry from the last draw/resize/scroll (zero reflow on `pointermove`).
    pub(crate) fn cached_grid(&self) -> Option<pointer::Grid> {
        self.cached_grid.get()
    }

    /// Refreshes [`Self::cached_grid`] on resize or visual-viewport scroll events.
    pub(crate) fn refresh_cached_grid(&self) {
        if self.stopped() {
            return;
        }
        let (Some((left, top, _, _)), Some((cell_w, cell_h)), Some(size)) =
            (dom::term_rect(), self.cell_metrics.get(), self.told.get())
        else {
            return;
        };
        self.cached_grid.set(Some(pointer::Grid {
            left,
            top,
            cell_width: f64::from(cell_w),
            cell_height: f64::from(cell_h),
            columns: size.width,
            rows: size.height,
        }));
    }

    /// Updates `#term`'s hover cursor class for grid cell `(col, row)` only when the hint
    /// changes (zero DOM writes on steady hover; skips while busy to avoid borrow panics).
    pub(crate) fn update_hover_cursor(&self, col: u16, row: u16) {
        if self.stopped() {
            return;
        }
        self.last_hover_cell.set(Some((col, row)));
        if self.busy.get() {
            return;
        }
        let Ok(app) = self.app.try_borrow() else {
            return;
        };
        let hint = app.cursor_kind_at(col, row);
        drop(app);
        self.set_term_cursor(hint);
    }

    /// Tracks whether a non-touch mouse/pen press is currently held on `#term` so
    /// redraws during a drag preserve the drag-start hover cursor.
    pub(crate) fn set_pointer_held(&self, held: bool) {
        self.pointer_held.set(held);
    }

    /// Resets `#term`'s hover cursor class to the default arrow and clears the resting cell.
    pub(crate) fn reset_hover_cursor(&self) {
        self.last_hover_cell.set(None);
        self.set_term_cursor(CursorHint::Default);
    }

    /// Applies `hint` to `#term` only when it differs from `last_cursor`.
    pub(crate) fn set_term_cursor(&self, hint: CursorHint) {
        if self.last_cursor.replace(hint) == hint {
            return;
        }
        dom::set_term_cursor(hint);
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

    /// Checks the visual viewport against the pin written last and, if it changed with no
    /// event to say so (iOS standalone web apps sometimes end a keyboard's dismissal without
    /// a last `visualViewport` `resize`, which left a blank band the keyboard's height),
    /// does what its listeners do: the pin, `resize` on `window` for a new size, the text
    /// field's overlay for a pan. Reads only while nothing changed. Outside any draw:
    /// `resize` takes ratzilla's grid out until the next frame.
    pub(crate) fn recheck_viewport(&self) {
        if self.stopped() {
            return;
        }
        let Some(watch) = &self.viewport_watch else {
            return;
        };
        if watch.recheck() == viewport::PinChange::Moved {
            self.sync_overlay_rect();
        }
    }

    /// After `#field-text`, `#field-line`, or `#field-secret` lost the focus: the keyboard goes away, and
    /// the pin is checked again once it has settled ([`viewport::SETTLE_AFTER_BLUR_MS`])
    /// rather than at the next beat only. Each timer holds the shell weakly, runs once and
    /// does nothing after the shell stopped.
    pub(crate) fn recheck_viewport_after_blur(self: &Rc<Self>) {
        if self.stopped() || self.viewport_watch.is_none() {
            return;
        }
        for delay in viewport::SETTLE_AFTER_BLUR_MS {
            let weak = Rc::downgrade(self);
            let deadline = Instant::now() + Duration::from_millis(delay);
            wasm_bindgen_futures::spawn_local(async move {
                sleep_until(deadline).await;
                if let Some(shell) = weak.upgrade() {
                    shell.recheck_viewport();
                }
            });
        }
    }

    /// Lazily fetches and installs `syntaxes-<hash>.packdump` once on the first
    /// highlightable code block (verified by SHA-384 SRI, cached offline by `sw.js`
    /// afterwards). Leaves code blocks cleanly plain if the browser is offline and stops
    /// permanently on non-network failures (bad status, oversized body, or decode error).
    fn maybe_fetch_syntaxes(self: &Rc<Self>) {
        if self.stopped() || self.syntaxes_state.get() != page::SyntaxFetchState::Idle {
            return;
        }
        let Some(meta) = dom::meta("syntaxes") else {
            return;
        };
        let Some((path, integrity)) = page::parse_syntaxes_meta(&meta) else {
            return;
        };
        let path = path.to_owned();
        let integrity = integrity.to_owned();
        self.syntaxes_state.set(page::SyntaxFetchState::Loading);
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = match fetch_syntaxes_bytes(&path, &integrity).await {
                Ok(bytes) if install_syntaxes(&bytes).is_ok() => {
                    page::SyntaxFetchOutcome::Installed
                }
                Ok(_) => page::SyntaxFetchOutcome::InvalidResponse,
                Err(outcome) => outcome,
            };
            let Some(shell) = weak.upgrade() else {
                return;
            };
            if shell.stopped() {
                return;
            }
            let next = page::syntax_state_after_fetch(outcome);
            shell.syntaxes_state.set(next);
            match next {
                page::SyntaxFetchState::Loaded => shell.run(Work::SyntaxesLoaded),
                page::SyntaxFetchState::FailedPermanent => {
                    dom::log_kind("the syntax pack could not be loaded");
                }
                page::SyntaxFetchState::FailedOffline
                | page::SyntaxFetchState::Idle
                | page::SyntaxFetchState::Loading => {}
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

fn default_cell_colors(colors: PageColors, scheme: ColorScheme) -> DefaultCellColors {
    let (fallback_fg, fallback_bg) = match scheme {
        ColorScheme::Light => ((0, 0, 0), (244, 241, 234)),
        ColorScheme::Dark => ((220, 215, 186), (22, 22, 29)),
    };
    let fg = colors.fg.map_or(fallback_fg, |[r, g, b]| (r, g, b));
    let bg = colors.bg.map_or(fallback_bg, |[r, g, b]| (r, g, b));
    (fg, bg)
}

async fn fetch_syntaxes_bytes(
    path: &str,
    integrity: &str,
) -> Result<Vec<u8>, page::SyntaxFetchOutcome> {
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, RequestMode, RequestRedirect, Response};

    let window = dom::window().ok_or(page::SyntaxFetchOutcome::InvalidResponse)?;
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_integrity(integrity);
    init.set_mode(RequestMode::SameOrigin);
    init.set_redirect(RequestRedirect::Error);
    let request = Request::new_with_str_and_init(path, &init)
        .map_err(|_| page::SyntaxFetchOutcome::InvalidResponse)?;
    let value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| page::SyntaxFetchOutcome::NetworkError)?;
    let response: Response = value
        .dyn_into()
        .map_err(|_| page::SyntaxFetchOutcome::InvalidResponse)?;
    if !response.ok() || response.redirected() {
        return Err(page::SyntaxFetchOutcome::InvalidResponse);
    }
    let buf_promise = response
        .array_buffer()
        .map_err(|_| page::SyntaxFetchOutcome::InvalidResponse)?;
    let buf = JsFuture::from(buf_promise)
        .await
        .map_err(|_| page::SyntaxFetchOutcome::NetworkError)?;
    let bytes = js_sys::Uint8Array::new(&buf);
    if bytes.length() == 0 || (bytes.length() as usize) > MAX_SYNTAX_PACK_BYTES {
        return Err(page::SyntaxFetchOutcome::InvalidResponse);
    }
    Ok(bytes.to_vec())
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
