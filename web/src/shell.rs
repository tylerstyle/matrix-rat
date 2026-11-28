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
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_rat_engine::engine::{
    App, ColorScheme, Config, InputEvent, Instant, KeyEvent, MissedTickBehavior, NothingHere,
    NotificationPermission, OsRequest, Picked, Platform, Storage, draw, interval, sleep_until,
};
use ratzilla::CellSized;
use ratzilla::DomBackend;
use ratzilla::ratatui::Terminal;
use ratzilla::ratatui::layout::Size;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::Element;

use crate::storage::{BrowserStorage, LocalStore, MemoryStore};
use crate::{dom, files_dom, listen, page, pointer};

/// The module stopped: a panic ran its hook (the module runs no more after it, but a
/// listener of the page may still call in). Nothing is done after it.
pub(crate) static STOPPED: AtomicBool = AtomicBool::new(false);

/// Something that happened, for the app.
pub(crate) enum Work {
    Input(InputEvent),
    /// The 250 ms beat: `App::on_tick`.
    Tick,
    /// A search's debounce deadline may have come.
    Deadlines,
    /// The system's colour scheme changed.
    Scheme(ColorScheme),
    /// Files from the picker, a paste or a drop: `App::on_files`.
    Files(Vec<Picked>),
    /// A link could not be opened: the app says so.
    OpenRefused,
    /// The text could not be put on the clipboard: the app says so.
    CopyFailed,
    /// The browser answered the question about notifications.
    NotificationPermission(NotificationPermission),
}

/// What the app asked for during a piece of work, carried out once it is no longer
/// borrowed.
#[derive(Default)]
struct Effects {
    requests: Vec<OsRequest>,
    copy: Option<String>,
    title: Option<String>,
    quit: bool,
}

impl Effects {
    fn take(app: &mut App) -> Self {
        // Step 18 (part 2): notifications while the app is open, shown with the service
        // worker (step 17) once the app has them allowed. Taken all the same, as the
        // terminal's loop does each turn: it also asks for the senders' avatars.
        let _ = app.take_notices_with_icons();
        Self {
            requests: app.take_os_requests(),
            copy: app.take_pending_copy(),
            title: None,
            quit: app.should_quit(),
        }
    }
}

pub(crate) struct Shell {
    app: RefCell<App>,
    terminal: RefCell<Terminal<DomBackend>>,
    /// Work that came while other work was under way.
    queue: RefCell<VecDeque<Work>>,
    /// Work is under way (a listener's, or a frame's): new work waits in the queue.
    busy: Cell<bool>,
    /// An animation frame is asked for.
    frame_asked: Cell<bool>,
    /// The animation frame's callback, made once.
    on_frame: OnceCell<Closure<dyn FnMut()>>,
    /// The size the app was last told (`Resize`).
    told: Cell<Option<Size>>,
    /// The `window_title` setting as it was at the last frame.
    title_on: Cell<bool>,
    /// The search deadline a timer waits for.
    armed: Cell<Option<Instant>>,
    /// The app quit: the page shows so, and nothing more is done.
    closed: Cell<bool>,
    /// The hidden file picker and the sequential reader for picked/pasted/dropped files.
    files: files_dom::Files,
}

impl Shell {
    /// Builds the app on the demo's data, the grid in `#term` and the listeners, and
    /// starts the beat and the first frame.
    pub(crate) fn start() -> Result<Rc<Self>, &'static str> {
        let storage: Box<dyn Storage> = match LocalStore::of_page() {
            Some(local) => Box::new(BrowserStorage::new(local)),
            None => {
                dom::log_kind("no storage in this browser: nothing is kept after the page");
                Box::new(BrowserStorage::new(MemoryStore::default()))
            }
        };
        let config = Config::load_from(storage.as_ref()).unwrap_or_else(|_| {
            // The terminal stops on a configuration that is not TOML; a page that does
            // not start could not be mended here, so it starts with the defaults.
            dom::log_kind("the stored settings could not be read: the defaults are used");
            dom::set_text(
                "bar-note",
                "Settings could not be read: the defaults are used",
            );
            Config::default()
        });
        // The browser's probes find nothing to run, as the engine's `NothingHere`: no
        // player, recorder, editor, programs or desktop. A type of the shell's own
        // could not be one: `Probes` names the engine's own types.
        let mut app = App::new_in_scheme(
            &config,
            storage,
            Box::new(NothingHere),
            None,
            dom::color_scheme(),
        );
        // The browser: once, before the first event. It hides what the browser cannot
        // do (Quit, Suspend, the editor, the players, search everywhere, …) and the
        // settings that mean nothing here, and words the rest for it.
        app.set_platform(Platform::Browser);
        // What the browser says about notifications, asked of nobody: only a tap on
        // "Allow notifications" asks.
        app.on_notification_permission(dom::notification_permission());
        // The browser reports Shift-Enter and every modifier.
        app.set_keyboard_enhanced(true);
        // The demo, as `matrix-rat --demo`: nothing it changes is written (the
        // configuration and the saved messages are not stored). Step 11: the session.
        app.add_demo_space();

        let backend = DomBackend::new_by_id("term").map_err(|_| "the grid could not be made")?;
        let terminal = Terminal::new(backend).map_err(|_| "the grid could not be made")?;
        let files = files_dom::Files::new()?;
        let shell = Rc::new(Self {
            app: RefCell::new(app),
            terminal: RefCell::new(terminal),
            queue: RefCell::new(VecDeque::new()),
            busy: Cell::new(false),
            frame_asked: Cell::new(false),
            on_frame: OnceCell::new(),
            told: Cell::new(None),
            title_on: Cell::new(false),
            armed: Cell::new(None),
            closed: Cell::new(false),
            files,
        });
        let weak = Rc::downgrade(&shell);
        #[cfg(feature = "smoke-download")]
        SMOKE_SHELL.with(|slot| *slot.borrow_mut() = Some(weak.clone()));
        let _ = shell.on_frame.set(Closure::new(move || {
            if let Some(shell) = weak.upgrade() {
                shell.frame();
            }
        }));
        listen::install(&shell)?;
        shell.beat();
        shell.ask_frame();
        Ok(shell)
    }

    /// Whether nothing more is to be done: the app quit, or the module stopped.
    pub(crate) fn stopped(&self) -> bool {
        self.closed.get() || STOPPED.load(Ordering::Relaxed)
    }

    pub(crate) fn files(&self) -> &files_dom::Files {
        &self.files
    }

    /// Whether the app handles `key` in its current screen (docs/WEB-PHASE-2.md §2).
    pub(crate) fn binds(&self, key: KeyEvent) -> bool {
        self.app.try_borrow().is_ok_and(|app| app.binds(key))
    }

    /// Does `work` now, or, if other work is under way (a DOM call of its effects fired
    /// this event), right after it.
    pub(crate) fn run(self: &Rc<Self>, work: Work) {
        if self.stopped() {
            return;
        }
        self.queue.borrow_mut().push_back(work);
        if self.busy.replace(true) {
            return;
        }
        self.drain();
        self.busy.set(false);
        self.settle();
    }

    /// Does the work in the queue, each with its effects.
    fn drain(self: &Rc<Self>) {
        loop {
            if self.stopped() {
                self.queue.borrow_mut().clear();
                return;
            }
            let next = self.queue.borrow_mut().pop_front();
            let Some(work) = next else {
                return;
            };
            let effects = {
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
                    Work::Tick => app.on_tick(),
                    // Each does its search only if its deadline has come.
                    Work::Deadlines => {
                        app.tick_global_search();
                        app.tick_user_search();
                        app.tick_dir_search();
                    }
                    Work::Scheme(scheme) => app.on_color_scheme(scheme),
                    Work::Files(files) => app.on_files(files),
                    Work::OpenRefused => app.on_open_refused(),
                    Work::CopyFailed => app.on_copy_failed(),
                    Work::NotificationPermission(permission) => {
                        app.on_notification_permission(permission);
                    }
                }
                Effects::take(&mut app)
            };
            self.carry_out(effects);
            // Step 15: the text field follows `App::text_focus()` here.
        }
    }

    /// After the work: a frame if the app changed, a timer for the earliest search
    /// deadline.
    fn settle(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let (dirty, deadline) = {
            let mut app = self.app.borrow_mut();
            let deadline = [
                app.search_debounce_deadline(),
                app.user_search_debounce_deadline(),
                app.dir_search_debounce_deadline(),
            ]
            .into_iter()
            .flatten()
            .min();
            (app.take_dirty(), deadline)
        };
        if dirty {
            self.ask_frame();
        }
        if let Some(deadline) = deadline {
            self.arm(deadline);
        }
    }

    /// Asks for one animation frame, if none is asked for yet. Every window resize asks
    /// for one, dirty or not: ratzilla takes its grid out of the page on a resize and
    /// puts it back only in its next draw.
    pub(crate) fn ask_frame(&self) {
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
        if !matches!(asked, Some(Ok(_))) {
            self.frame_asked.set(false);
        }
    }

    /// The animation frame: the size first, then the draw, then the work that came
    /// meanwhile.
    fn frame(self: &Rc<Self>) {
        self.frame_asked.set(false);
        if self.stopped() {
            return;
        }
        if self.busy.replace(true) {
            // Never: a frame does not run inside a listener. Drawn in the next one.
            self.ask_frame();
            return;
        }
        let effects = self.draw();
        self.carry_out(effects);
        self.drain();
        self.busy.set(false);
        self.settle();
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
        if terminal.draw(|frame| draw(frame, &mut app)).is_err() {
            dom::log_kind("a frame could not be drawn");
        }
        app.after_draw();
        let mut effects = Effects::take(&mut app);
        effects.title = self.title(&mut app);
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

    /// Does what the app asked: links, the clipboard, the title, the end.
    fn carry_out(self: &Rc<Self>, effects: Effects) {
        for request in effects.requests {
            match request {
                OsRequest::Open(target) => {
                    if !dom::open(&target) {
                        self.run(Work::OpenRefused);
                    }
                }
                OsRequest::RaiseWindow(_) => dom::raise(),
                // There is no cache of icon files in the browser.
                OsRequest::ClearNoticeIcons => {}
                // "Allow notifications" in the settings: asked now, inside the key or
                // the tap that chose it.
                OsRequest::RequestNotificationPermission => {
                    let weak = Rc::downgrade(self);
                    dom::ask_notifications(move |permission| {
                        run_from(&weak, Work::NotificationPermission(permission));
                    });
                }
                // Hidden `<input type="file">`, opened inside this gesture (`accept="image/*"`
                // for pictures only, `multiple`); chosen files come back via `Work::Files`.
                OsRequest::PickFiles {
                    images_only,
                    multiple,
                } => self.files.pick(images_only, multiple),
                // A `Blob` of the bytes with their type, an `<a download>` with the already
                // cleaned name, clicked now and its object URL revoked after a delay.
                OsRequest::Download { name, mime, bytes } => {
                    files_dom::download(&name, &mime, &bytes);
                }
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
        if self.closed.replace(true) {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.shut_down_worker();
        }
        dom::show_stopped("Closed. Reload to start again.");
    }

    /// The grid as it is on the page now, for the pointer's cell.
    pub(crate) fn grid(&self, term: &Element) -> Option<pointer::Grid> {
        let terminal = self.terminal.try_borrow().ok()?;
        let size = terminal.size().ok()?;
        let (cell_width, cell_height) = terminal.backend().cell_size_css_px();
        let rect = term.get_bounding_client_rect();
        Some(pointer::Grid {
            left: rect.left(),
            top: rect.top(),
            cell_width: f64::from(cell_width),
            cell_height: f64::from(cell_height),
            columns: size.width,
            rows: size.height,
        })
    }

    /// The 250 ms beat (`App::on_tick`), missed beats dropped, as the terminal's.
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

/// Runs `work` on the shell, if it is still there and going; whether it is.
fn run_from(shell: &Weak<Shell>, work: Work) -> bool {
    let Some(shell) = shell.upgrade() else {
        return false;
    };
    if shell.stopped() {
        return false;
    }
    shell.run(work);
    true
}

#[cfg(feature = "smoke-download")]
thread_local! {
    static SMOKE_SHELL: RefCell<Option<Weak<Shell>>> = const { RefCell::new(None) };
}

/// Off in release builds (`--features smoke-download` only): feeds an `OsRequest::Download`
/// through the live shell's `carry_out` path so `check/smoke.mjs` can verify real Chromium
/// downloads before step 11 merges logged-in sessions.
#[cfg(feature = "smoke-download")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn smoke_download(name: &str, mime: &str, bytes: &[u8]) {
    let shell = SMOKE_SHELL.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
    let Some(shell) = shell else {
        return;
    };
    if shell.stopped() {
        return;
    }
    shell.carry_out(Effects {
        requests: vec![OsRequest::Download {
            name: name.to_owned(),
            mime: mime.to_owned(),
            bytes: bytes.to_vec(),
        }],
        ..Effects::default()
    });
}
